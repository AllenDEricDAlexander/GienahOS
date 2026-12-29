//! Gienah Node's paired-panel policy. The network and local Web endpoints
//! share one bounded command history. Neither endpoint waits for the UART.
//! In both SDK and simulation, only the board's polling worker owns the port.
mod command;
mod log;
#[cfg(feature = "mqtt")]
pub(crate) mod mqtt;
mod output;
#[cfg(feature = "web")]
pub(crate) mod web;

use command::{History, State};
use gienah_os_core::cell::SyncCell;
use gienah_service::panel_link::{
    GatewayEndpoint, GatewayEvent, GatewaySnapshot, GatewayStatus, GatewayVision,
};
pub use gienah_service::panel_link::{PanelIo, UartStats};
use log::{Log, Path};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Identity {
    gateway: u32,
    panel: u32,
    session: u32,
}

impl From<&GatewaySnapshot> for Identity {
    fn from(s: &GatewaySnapshot) -> Self {
        Self {
            gateway: s.gateway_boot,
            panel: s.panel_boot,
            session: s.session,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct LinkState {
    identity: Identity,
    online: bool,
}

impl From<&GatewaySnapshot> for LinkState {
    fn from(s: &GatewaySnapshot) -> Self {
        Self {
            identity: s.into(),
            online: s.sample.is_some(),
        }
    }
}

struct Policy {
    history: History,
    log: Log,
    link: LinkState,
    network: GatewayStatus,
    updating: bool,
    report_now: bool,
}

impl Policy {
    const fn new() -> Self {
        Self {
            history: History::new(),
            log: Log::new(),
            link: LinkState {
                identity: Identity {
                    gateway: 0,
                    panel: 0,
                    session: 0,
                },
                online: false,
            },
            network: GatewayStatus {
                wifi: false,
                mqtt: false,
                rssi: 0,
                rtt_ms: None,
                retries: 0,
                timeouts: 0,
            },
            updating: false,
            report_now: true,
        }
    }

    fn event(&mut self, now: u32, event: GatewayEvent) {
        let identity = self.link.identity;
        match event {
            GatewayEvent::Sent { seq, retry } => {
                if let Some(c) = self.history.current().filter(|c| c.seq == seq) {
                    if c.status == State::Pending {
                        c.update(State::Sent, None);
                    }
                    self.log
                        .push(
                            now,
                            c.identity,
                            Path::Tx,
                            if retry { "RETRY" } else { "SET" },
                            seq,
                            Some(u32::from(c.target)),
                        )
                        .command_id = c.id;
                }
            }
            GatewayEvent::Completed { seq, status, value } => {
                if let Some(c) = self.history.current().filter(|c| c.seq == seq) {
                    c.update(status.into(), value);
                    let (path, kind) = match c.status {
                        State::Unknown => (Path::Local, "TIMEOUT"),
                        State::Applied => (Path::Rx, "RESULT"),
                        s => (Path::Rx, s.name()),
                    };
                    self.log
                        .push(now, c.identity, path, kind, seq, value.map(u32::from))
                        .command_id = c.id;
                    self.report_now = true;
                }
            }
            GatewayEvent::Panel(e) => {
                let origin = Identity {
                    gateway: e.gateway_boot,
                    session: e.session,
                    ..identity
                };
                let mut id = gienah_service::json::FixedStr::new();
                if e.seq != 0 && matches!(e.kind, "SET" | "REJECTED" | "DUPLICATE") {
                    if let Some(trace) = self
                        .history
                        .trace(origin, e.seq)
                        .or_else(|| self.log.trace(origin, e.seq))
                    {
                        id.set_str(trace);
                    }
                }
                self.log
                    .push(now, origin, Path::Panel, e.kind, e.seq, Some(e.value))
                    .command_id = id;
            }
            GatewayEvent::Missed(n) => self.log.drops = self.log.drops.wrapping_add(n),
        }
    }

    fn update_link(&mut self, now: u32, before: &GatewaySnapshot, after: &GatewaySnapshot) {
        let next = LinkState::from(after);
        if self.link != next {
            self.link = next;
            self.log.push(
                now,
                next.identity,
                Path::Local,
                if next.online { "ONLINE" } else { "OFFLINE" },
                0,
                None,
            );
            self.report_now = true;
        }
        for (kind, old, new) in [
            (
                "OVERFLOW",
                before.traffic.uart.rx_overflow,
                after.traffic.uart.rx_overflow,
            ),
            ("CRC", before.traffic.crc_errors, after.traffic.crc_errors),
            (
                "FORMAT",
                before.traffic.format_errors,
                after.traffic.format_errors,
            ),
            ("STALE", before.counters.stale, after.counters.stale),
            ("TX_BUSY", before.traffic.tx_busy, after.traffic.tx_busy),
        ] {
            if old != new {
                self.log
                    .push(now, next.identity, Path::Local, kind, 0, Some(new));
            }
        }
        // A RESULT may arrive just before a periodic sample. Issue a fresh
        // telemetry report as soon as the measured software state changes.
        if before.sample.map(|s| s.brightness) != after.sample.map(|s| s.brightness) {
            self.report_now = true;
        }
    }
}

struct Gateway {
    endpoint: Option<GatewayEndpoint>,
    policy: Policy,
}

static GATEWAY: SyncCell<Gateway> = SyncCell::new(Gateway {
    endpoint: None,
    policy: Policy::new(),
});
pub(super) static VISION: SyncCell<GatewayVision> = SyncCell::new(GatewayVision::new());

pub(crate) fn init(boot: u32) {
    GATEWAY
        .try_with(|g| {
            g.endpoint = Some(GatewayEndpoint::new(boot));
            g.policy.link.identity.gateway = boot;
        })
        .expect("gateway init before workers");
}

/// Use the station snapshot already collected by the network worker. Do not
/// take an IotState/network lease from a serial callback or a formatting path.
pub(crate) fn network(now: u32, wifi: bool, mqtt: bool, rssi: i8, updating: bool) {
    let _ = GATEWAY.try_with(|g| {
        let p = &mut g.policy;
        p.updating = updating;
        if p.network.wifi != wifi {
            p.log.push(
                now,
                p.link.identity,
                Path::Local,
                if wifi { "WIFI_UP" } else { "WIFI_DOWN" },
                0,
                None,
            );
        }
        if p.network.mqtt != mqtt {
            p.log.push(
                now,
                p.link.identity,
                Path::Local,
                if mqtt { "MQTT_UP" } else { "MQTT_DOWN" },
                0,
                None,
            );
            p.report_now = true;
        }
        p.network.wifi = wifi;
        p.network.mqtt = mqtt;
        p.network.rssi = rssi;
    });
}

pub fn poll(now: u32, io: &mut impl PanelIo) {
    let _ = GATEWAY.try_with(|g| {
        let Some(endpoint) = g.endpoint.as_mut() else {
            return;
        };
        let p = &mut g.policy;
        let before = endpoint.snapshot(now);
        let polled = VISION
            .try_with(|vision| {
                endpoint.poll_with_vision(now, io, p.network, vision, |e| p.event(now, e));
            })
            .is_some();
        if !polled {
            endpoint.poll(now, io, p.network, |e| p.event(now, e));
        }
        p.update_link(now, &before, &endpoint.snapshot(now));
        if let Some(c) = p.history.current().filter(|c| !c.started) {
            // A reset, OTA or link loss between submission and transmission
            // must not deliver a stale operation into a new session.
            let remaining_ms = c.remaining_ms(now);
            let reject = if remaining_ms == 0 {
                Some(State::Expired)
            } else if !p.link.online || p.link.identity != c.identity {
                Some(State::Offline)
            } else if p.updating {
                Some(State::Busy)
            } else {
                None
            };
            if let Some(s) = reject {
                c.update(s, None);
                p.log
                    .push(now, c.identity, Path::Local, s.name(), c.seq, None)
                    .command_id = c.id;
                return;
            }
            c.started = true;
            let (seq, value) = (c.seq, c.target);
            endpoint.set_brightness(now, io, seq, value, remaining_ms, |e| p.event(now, e));
        }
    });
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
