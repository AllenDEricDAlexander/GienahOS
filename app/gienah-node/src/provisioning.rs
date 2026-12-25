//! Wi-Fi provisioning is device policy. The HTTP handler only commits a
//! request. A network worker switches interfaces after the reply is closed.

use super::config::{SETUP_AP, SETUP_AP_PASSWORD};
use super::with_iot_state;
use gienah_os_core::{device, kinfo, kwarn};
use gienah_service::json::FixedStr;

const REPLY_GRACE_MS: u32 = 500;
const JOIN_TIMEOUT_MS: u32 = 20_000;
const PORTAL_RETRY_MS: u32 = 5_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Phase {
    Idle,
    AwaitingReply,
    Grace(u32),
    Joining(u32),
    RetryPortal(u32),
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    None,
    Join,
    Recover,
}

impl Phase {
    pub(super) fn pending(self) -> bool {
        matches!(
            self,
            Self::AwaitingReply | Self::Grace(_) | Self::Joining(_)
        )
    }

    pub(super) fn reply_pending(self) -> bool {
        matches!(self, Self::AwaitingReply | Self::Grace(_))
    }

    pub(super) fn response_closed(&mut self, now: u32) {
        if *self == Self::AwaitingReply {
            *self = Self::Grace(now);
        }
    }

    fn step(&mut self, now: u32, online: bool) -> Action {
        match *self {
            Self::Grace(start) if now.wrapping_sub(start) >= REPLY_GRACE_MS => {
                *self = Self::Joining(now);
                Action::Join
            }
            Self::Joining(_) | Self::RetryPortal(_) if online => {
                *self = Self::Idle;
                Action::None
            }
            Self::Joining(start) if now.wrapping_sub(start) >= JOIN_TIMEOUT_MS => Action::Recover,
            Self::RetryPortal(start) if now.wrapping_sub(start) >= PORTAL_RETRY_MS => {
                Action::Recover
            }
            _ => Action::None,
        }
    }
}

pub(super) fn start_portal(now: u32) {
    let result = device::with_net(|net| net.start_config_portal(SETUP_AP, SETUP_AP_PASSWORD));
    with_iot_state(|state| {
        state.http_rebind = true;
        state.restart_mqtt = true;
        state.wifi_phase = if result.is_ok() {
            Phase::Idle
        } else {
            Phase::RetryPortal(now)
        };
    });
    if let Ok(ip) = result {
        kinfo!(
            "[WiFi] Setup AP '{}' IP={}.{}.{}.{}",
            SETUP_AP,
            ip[0],
            ip[1],
            ip[2],
            ip[3]
        );
    } else {
        kwarn!("[WiFi] Setup AP unavailable, retrying");
    }
}

#[inline(never)]
fn join(now: u32) {
    // Never hold the product mutex across a serial association command.
    let (ssid, password) = with_iot_state(|state| {
        let mut ssid = FixedStr::<33>::new();
        let mut password = FixedStr::<65>::new();
        ssid.set_str(state.config.wifi_ssid_str());
        password.set_str(state.config.wifi_pass_str());
        (ssid, password)
    });
    if device::with_net(|net| net.connect_ap(ssid.as_str(), password.as_str())).is_err() {
        start_portal(now);
        return;
    }
    with_iot_state(|state| {
        state.http_rebind = true;
        state.restart_mqtt = true;
    });
}

/// Return true if the old station snapshot must be discarded this poll.
pub fn poll(now: u32, online: bool) -> bool {
    let action = with_iot_state(|state| state.wifi_phase.step(now, online));
    match action {
        Action::None => return false,
        Action::Join => join(now),
        Action::Recover => start_portal(now),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_for_close_and_allow_only_one_attempt_across_tick_wrap() {
        let mut phase = Phase::AwaitingReply;
        let sent = u32::MAX - 100;
        assert_eq!(phase.step(sent, true), Action::None);
        phase.response_closed(sent);
        phase.response_closed(sent.wrapping_add(300));
        let at = sent.wrapping_add(REPLY_GRACE_MS);
        assert_eq!(phase.step(at - 1, true), Action::None);
        assert_eq!(phase.step(at, true), Action::Join);
        assert_eq!(phase.step(at + 1, false), Action::None);
        assert_eq!(phase.step(at + JOIN_TIMEOUT_MS - 1, false), Action::None);
        assert_eq!(phase.step(at + JOIN_TIMEOUT_MS, false), Action::Recover);
    }

    #[test]
    fn successful_association_cancels_fallback_and_failed_ap_is_rate_limited() {
        let mut state = Phase::Joining(0);
        assert_eq!(state.step(1, true), Action::None);
        assert_eq!(state, Phase::Idle);
        assert_eq!(state.step(JOIN_TIMEOUT_MS, false), Action::None);
        state = Phase::RetryPortal(42);
        assert_eq!(state.step(41 + PORTAL_RETRY_MS, false), Action::None);
        assert_eq!(state.step(42 + PORTAL_RETRY_MS, false), Action::Recover);
    }
}
