//! Only typed metadata is stored. No cookies, network credentials, JSON
//! bodies or debug strings can enter this ring from an untrusted request.
use super::Identity;
use gienah_service::json::FixedStr;

pub(super) const LIMIT: usize = 32;

#[derive(Clone, Copy, Debug)]
pub(super) enum Path {
    Local,
    Tx,
    Rx,
    Panel,
}
impl Path {
    pub fn source(self) -> &'static str {
        if matches!(self, Self::Panel) {
            "panel"
        } else {
            "gateway"
        }
    }
    pub fn direction(self) -> &'static str {
        match self {
            Self::Tx => "tx",
            Self::Rx => "rx",
            _ => "local",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Record {
    pub id: u32,
    pub tick: u32,
    pub identity: Identity,
    pub path: Path,
    pub kind: &'static str,
    pub seq: u16,
    pub value: Option<u32>,
    // The command cache may turn over while the broker is offline. Keep
    // the original trace with each event through publication and paging.
    pub command_id: FixedStr<40>,
}

impl Record {
    pub fn level(&self) -> &'static str {
        match self.kind {
            "OVERFLOW" | "TIMEOUT" | "UNKNOWN" => "ERROR",
            "ONLINE" | "SET" | "RESULT" | "APPLIED" | "MQTT_UP" | "WIFI_UP" => "INFO",
            _ => "WARN",
        }
    }
}

#[derive(Default)]
pub(super) struct Log {
    items: [Option<Record>; LIMIT],
    head: usize,
    unpublished: usize,
    serial: u32,
    pub drops: u32,
}

impl Log {
    pub const fn new() -> Self {
        Self {
            items: [None; LIMIT],
            head: 0,
            unpublished: 0,
            serial: 0,
            drops: 0,
        }
    }

    pub fn push(
        &mut self,
        now: u32,
        identity: Identity,
        path: Path,
        kind: &'static str,
        seq: u16,
        value: Option<u32>,
    ) -> &mut Record {
        if self.unpublished == LIMIT {
            self.drops = self.drops.wrapping_add(1);
        } else {
            self.unpublished += 1;
        }
        self.serial = self.serial.wrapping_add(1).max(1);
        let index = self.head;
        self.head = (index + 1) % LIMIT;
        self.items[index].insert(Record {
            id: self.serial,
            tick: now,
            identity,
            path,
            kind,
            seq,
            value,
            command_id: FixedStr::new(),
        })
    }

    pub fn trace(&self, identity: Identity, seq: u16) -> Option<&str> {
        self.items
            .iter()
            .flatten()
            .find(|item| item.seq == seq && item.identity == identity && item.command_id.len > 0)
            .map(|item| item.command_id.as_str())
    }

    #[cfg(feature = "web")]
    pub fn recent(&self, before: Option<u32>) -> impl Iterator<Item = &Record> {
        (1..=LIMIT)
            .filter_map(move |n| self.items[(self.head + LIMIT - n) % LIMIT].as_ref())
            .filter(move |item| {
                before.map_or(true, |cursor| (cursor.wrapping_sub(item.id) as i32) > 0)
            })
    }
    #[cfg(feature = "mqtt")]
    pub fn pending(&self) -> Option<&Record> {
        if self.unpublished == 0 {
            return None;
        }
        self.items[(self.head + LIMIT - self.unpublished) % LIMIT].as_ref()
    }
    #[cfg(feature = "mqtt")]
    pub fn published(&mut self, id: u32) {
        if self.pending().is_some_and(|r| r.id == id) {
            self.unpublished -= 1;
        }
    }
}
