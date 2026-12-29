//! One in-flight command across HTTP and MQTT. Never turn a packet into a
//! shell line. Keep the command identity separate from the UART sequence.
use super::{Identity, LinkState};
use core::fmt::Write;
use gienah_service::{json::FixedStr, panel_link::Status};

pub(super) const TTL_MS: u32 = 5_000;
const RECORDS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum State {
    Pending,
    Sent,
    Applied,
    Rejected,
    Busy,
    Offline,
    Unknown,
    Conflict,
    Expired,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Sent => "SENT",
            Self::Applied => "APPLIED",
            Self::Rejected => "REJECTED",
            Self::Busy => "BUSY",
            Self::Offline => "OFFLINE",
            Self::Unknown => "UNKNOWN",
            Self::Conflict => "CONFLICT",
            Self::Expired => "EXPIRED",
        }
    }
    pub fn active(self) -> bool {
        matches!(self, Self::Pending | Self::Sent)
    }
}

impl From<Status> for State {
    fn from(status: Status) -> Self {
        match status {
            Status::Applied => Self::Applied,
            Status::Invalid => Self::Rejected,
            Status::Busy => Self::Busy,
            Status::Offline => Self::Offline,
            Status::Timeout => Self::Unknown,
            Status::Conflict => Self::Conflict,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Command {
    pub id: FixedStr<40>,
    pub identity: Identity,
    pub remote: bool,
    pub target: u8,
    pub actual: Option<u8>,
    pub seq: u16,
    pub status: State,
    pub reference_tick: u32,
    pub ttl_ms: u32,
    pub started: bool,
    pub ack_pending: bool,
}

impl Command {
    pub fn new(identity: Identity, now: u32, value: u8) -> Self {
        Self {
            id: FixedStr::new(),
            identity,
            remote: false,
            target: value,
            actual: None,
            seq: 0,
            status: State::Pending,
            reference_tick: now,
            ttl_ms: TTL_MS,
            started: false,
            ack_pending: false,
        }
    }

    pub fn expired(&self, now: u32) -> bool {
        self.remaining_ms(now) == 0
    }

    pub fn remaining_ms(&self, now: u32) -> u32 {
        if self.ttl_ms > TTL_MS {
            return 0;
        }
        self.ttl_ms
            .saturating_sub(now.wrapping_sub(self.reference_tick))
    }

    pub fn update(&mut self, state: State, actual: Option<u8>) {
        self.status = state;
        self.actual = actual;
        self.ack_pending = self.remote;
    }
}

#[derive(Default)]
pub(super) struct History {
    slots: [Option<Command>; RECORDS],
    next: usize,
    next_seq: u16,
    web_serial: u32,
    // Refusals must not displace an in-flight command or change the local
    // last-command display. Keep their exact result for the replay window.
    #[cfg(feature = "mqtt")]
    refused: [Option<Command>; 4],
    #[cfg(feature = "mqtt")]
    saturated_at: Option<u32>,
}

impl History {
    pub const fn new() -> Self {
        Self {
            slots: [None; RECORDS],
            next: 0,
            next_seq: 0,
            web_serial: 0,
            #[cfg(feature = "mqtt")]
            refused: [None; 4],
            #[cfg(feature = "mqtt")]
            saturated_at: None,
        }
    }

    pub fn latest(&self) -> Option<&Command> {
        self.slots[(self.next + RECORDS - 1) % RECORDS].as_ref()
    }
    pub fn current(&mut self) -> Option<&mut Command> {
        self.slots[(self.next + RECORDS - 1) % RECORDS]
            .as_mut()
            .filter(|c| c.status.active())
    }
    pub fn find(&self, id: &str) -> Option<&Command> {
        self.slots.iter().flatten().find(|c| c.id.as_str() == id)
    }
    #[cfg(feature = "mqtt")]
    pub fn remote(
        &mut self,
        now: u32,
        link: LinkState,
        cmd: Command,
        locked: bool,
    ) -> Option<Command> {
        let reject = |mut request: Command, status| {
            request.update(status, None);
            Some(request)
        };
        if let Some(prev) = self.find(cmd.id.as_str()).or_else(|| {
            self.refused
                .iter()
                .flatten()
                .find(|r| r.id.as_str() == cmd.id.as_str())
        }) {
            if prev.identity != cmd.identity || prev.target != cmd.target {
                return reject(cmd, State::Conflict);
            }
            return (!prev.status.active()).then_some(*prev);
        }
        if cmd.expired(now) {
            return reject(cmd, State::Expired);
        }
        if self
            .saturated_at
            .is_some_and(|t| now.wrapping_sub(t) < TTL_MS)
        {
            // Extend the guard for an ID we cannot individually retain.
            self.saturated_at = Some(now);
            return reject(cmd, State::Busy);
        }
        self.saturated_at = None;
        let refusal = if locked {
            State::Busy
        } else {
            self.enqueue(now, link, cmd).err()?
        };
        let result = reject(cmd, refusal);
        if let Some(entry) = self
            .refused
            .iter_mut()
            .find(|entry| entry.as_ref().map_or(true, |c| c.expired(now)))
        {
            *entry = result;
            result
        } else {
            // Bound RAM even during a flood. An untracked refusal must not
            // later become an accepted operation during the same TTL.
            self.saturated_at = Some(now);
            reject(cmd, State::Busy)
        }
    }

    pub fn trace(&self, identity: Identity, seq: u16) -> Option<&str> {
        self.slots
            .iter()
            .flatten()
            .find(|c| c.seq == seq && c.identity == identity)
            .map(|c| c.id.as_str())
    }
    #[cfg(feature = "mqtt")]
    pub fn next_ack(&mut self) -> Option<&mut Command> {
        (0..RECORDS)
            .map(|i| (self.next + i) % RECORDS)
            .find(|&i| self.slots[i].as_ref().is_some_and(|c| c.ack_pending))
            .and_then(|i| self.slots[i].as_mut())
    }
    pub fn busy(&self) -> bool {
        self.latest().is_some_and(|c| c.status.active())
    }
    pub fn can_enqueue(&self, now: u32) -> bool {
        !self.busy()
            && !self.slots[self.next]
                .as_ref()
                .is_some_and(|prev| prev.remote && !prev.expired(now))
    }

    /// Reserve the request before releasing the HTTP/MQTT callback. Never
    /// evict an unexpired remote ID to make space for an unrelated request.
    pub fn enqueue(
        &mut self,
        now: u32,
        link: LinkState,
        mut cmd: Command,
    ) -> Result<Command, State> {
        if cmd.expired(now) {
            return Err(State::Expired);
        }
        if cmd.target > 100 {
            return Err(State::Rejected);
        }
        if cmd.identity != link.identity {
            return Err(State::Conflict);
        }
        if !link.online {
            return Err(State::Offline);
        }
        if !self.can_enqueue(now) {
            return Err(State::Busy);
        }
        if self
            .latest()
            .is_some_and(|last| last.identity != cmd.identity)
        {
            self.next_seq = 0;
        }
        self.next_seq = self.next_seq.checked_add(1).ok_or(State::Busy)?;
        cmd.seq = self.next_seq;
        if !cmd.remote {
            self.web_serial = self.web_serial.wrapping_add(1);
            let _ = write!(
                cmd.id,
                "web-{:08x}-{:08x}",
                cmd.identity.gateway, self.web_serial
            );
        }
        self.slots[self.next] = Some(cmd);
        self.next = (self.next + 1) % RECORDS;
        Ok(cmd)
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    (1..=39).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The broker emits a flat object containing ASCII identifiers and decimal
/// integers. Reject duplicate keys, nested values, truncation, signs and
/// fractions instead of interpreting a valid prefix as a control.
#[cfg(feature = "mqtt")]
pub(super) fn parse(json: &str) -> Option<Command> {
    fn number(s: &str) -> Option<u32> {
        if s.len() > 1 && s.starts_with('0') || !s.bytes().all(|x| x.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }
    let mut cmd = Command::new(Identity::default(), 0, 0);
    cmd.remote = true;
    let mut seen = 0u8;
    let body = json.trim().strip_prefix('{')?.strip_suffix('}')?;
    for pair in body.split(',') {
        let (key, val) = pair.split_once(':')?;
        let v = val.trim();
        let bit = match key.trim() {
            "\"commandId\"" => {
                let id = v.strip_prefix('"')?.strip_suffix('"')?;
                if !valid_id(id) || id.starts_with("web-") {
                    return None;
                }
                cmd.id.set_str(id);
                1
            }
            "\"type\"" if v == "\"PANEL_BRIGHTNESS\"" => 2,
            "\"value\"" => {
                cmd.target = number(v)?.try_into().ok()?;
                4
            }
            "\"gatewayBoot\"" => {
                cmd.identity.gateway = number(v)?;
                8
            }
            "\"panelBoot\"" => {
                cmd.identity.panel = number(v)?;
                16
            }
            "\"session\"" => {
                cmd.identity.session = number(v)?;
                32
            }
            "\"gatewayTick\"" => {
                cmd.reference_tick = number(v)?;
                64
            }
            "\"ttlMs\"" => {
                cmd.ttl_ms = number(v)?;
                128
            }
            _ => return None,
        };
        if seen & bit != 0 {
            return None;
        }
        seen |= bit;
    }
    (seen == u8::MAX).then_some(cmd)
}
