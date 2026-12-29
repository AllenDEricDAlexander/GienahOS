//! Gienah Node — one device application with optional HTTP and MQTT endpoints.
//! The local controls and remote commands share one state and Flash record.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod config;
pub mod diagnostics;
mod interaction;
#[cfg(feature = "mqtt")]
pub mod mqtt;
#[cfg(feature = "panel-link")]
pub mod panel;
#[cfg(feature = "web")]
mod provisioning;
mod runtime;
#[cfg(feature = "shell")]
mod shell;
#[cfg(feature = "ota")]
mod update;
#[cfg(feature = "web")]
pub mod web;
pub mod wifi_probe;

pub use interaction::{initialize_button, Interaction};
pub use runtime::NetworkRuntime;
#[cfg(feature = "shell")]
pub use shell::register as register_shell;
#[cfg(feature = "mqtt")]
use wifi_probe::poll_scan;

pub mod led_fx {
    pub use gienah_service::led_fx::LedMode;
    pub type LedEffectController =
        gienah_service::led_fx::LedEffectController<{ super::config::BOARD_LED_PIN }>;
}

use config::{load_or_init_config, save_config, DeviceConfig};
use core::fmt::Write;
use gienah_kernel::{tick_count, KernelError, Mutex, Timeout};
use gienah_os_core::cell::SyncCell;
use gienah_os_core::{device, kinfo, kwarn, EventGroup, EventWaitMode};
use gienah_service::json::FixedStr;
#[cfg(feature = "ota")]
use gienah_service::ota::OtaManager;
use led_fx::LedEffectController;
use wifi_probe::WifiProbeState;

const EVT_NETWORK_WAKE: u32 = 1 << 0;

pub struct IotState {
    pub config: DeviceConfig,
    pub config_ready: bool,
    pub boot_id: FixedStr<24>,
    #[cfg(feature = "mqtt")]
    pub mqtt_client_id: FixedStr<40>,
    #[cfg(feature = "web")]
    pub session_token: [u8; 32],
    #[cfg(feature = "web")]
    pub csrf_token: [u8; 32],
    #[cfg(feature = "web")]
    pub session_since_ms: u32,
    #[cfg(feature = "web")]
    pub session_active: bool,
    #[cfg(feature = "web")]
    pub failed_logins: u8,
    #[cfg(feature = "web")]
    pub login_locked_until_ms: Option<u32>,
    pub page_visits: u32,
    #[cfg(feature = "web")]
    http_rebind: bool,
    #[cfg(feature = "web")]
    wifi_phase: provisioning::Phase,
    pub mqtt_connected: bool,
    pub restart_mqtt: bool,
    pub pending_visit_publish: bool,
    pub pending_status_publish: bool,
    #[cfg(feature = "mqtt")]
    pub last_handled_cmd_id: FixedStr<40>,
    pub led: LedEffectController,
    pub probe: WifiProbeState,
    #[cfg(feature = "ota")]
    pub ota: OtaManager,
    #[cfg(all(feature = "ota", feature = "mqtt"))]
    pub pending_ota_event: Option<gienah_service::ota::OtaStepEvent>,
}

impl IotState {
    pub const fn new() -> Self {
        Self {
            config: DeviceConfig::empty(),
            config_ready: false,
            boot_id: FixedStr::new(),
            #[cfg(feature = "mqtt")]
            mqtt_client_id: FixedStr::new(),
            #[cfg(feature = "web")]
            session_token: [0; 32],
            #[cfg(feature = "web")]
            csrf_token: [0; 32],
            #[cfg(feature = "web")]
            session_since_ms: 0,
            #[cfg(feature = "web")]
            session_active: false,
            #[cfg(feature = "web")]
            failed_logins: 0,
            #[cfg(feature = "web")]
            login_locked_until_ms: None,
            page_visits: 0,
            #[cfg(feature = "web")]
            http_rebind: true,
            #[cfg(feature = "web")]
            wifi_phase: provisioning::Phase::Idle,
            mqtt_connected: false,
            restart_mqtt: false,
            pending_visit_publish: false,
            pending_status_publish: false,
            #[cfg(feature = "mqtt")]
            last_handled_cmd_id: FixedStr::new(),
            led: LedEffectController::new(),
            probe: WifiProbeState::new(),
            #[cfg(feature = "ota")]
            ota: OtaManager::new(),
            #[cfg(all(feature = "ota", feature = "mqtt"))]
            pending_ota_event: None,
        }
    }

    pub fn changing_network(&self) -> bool {
        #[cfg(feature = "web")]
        {
            self.wifi_phase.pending()
        }
        #[cfg(not(feature = "web"))]
        {
            false
        }
    }

    pub fn http_reply_pending(&self) -> bool {
        #[cfg(feature = "web")]
        {
            self.wifi_phase.reply_pending()
        }
        #[cfg(not(feature = "web"))]
        {
            false
        }
    }

    pub fn ota_busy(&self) -> bool {
        #[cfg(feature = "ota")]
        {
            self.ota.is_busy()
        }
        #[cfg(not(feature = "ota"))]
        {
            false
        }
    }

    pub fn ota_status(&self) -> &'static str {
        #[cfg(feature = "ota")]
        {
            self.ota.last_status()
        }
        #[cfg(not(feature = "ota"))]
        {
            "DISABLED"
        }
    }

    pub fn ota_progress(&self) -> i32 {
        #[cfg(feature = "ota")]
        {
            self.ota.last_progress()
        }
        #[cfg(not(feature = "ota"))]
        {
            0
        }
    }

    pub fn ota_message(&self) -> &str {
        #[cfg(feature = "ota")]
        {
            self.ota.last_message()
        }
        #[cfg(not(feature = "ota"))]
        {
            ""
        }
    }

    /// Persist a proposed configuration before committing it to the live state.
    pub fn replace_config(&mut self, mut next: DeviceConfig) -> Result<(), ()> {
        if !self.config_ready {
            return Err(());
        }
        save_config(&mut next)?;
        self.config = next;
        Ok(())
    }

    #[cfg(feature = "web")]
    pub fn session_token_str(&self) -> &str {
        core::str::from_utf8(&self.session_token).unwrap_or("")
    }

    #[cfg(feature = "web")]
    pub fn csrf_token_str(&self) -> &str {
        core::str::from_utf8(&self.csrf_token).unwrap_or("")
    }

    /// Leave the setup AP up until the caller has sent its reply.
    #[cfg(feature = "web")]
    fn defer_wifi_join(&mut self) {
        self.wifi_phase = provisioning::Phase::AwaitingReply;
    }

    /// Called once per HTTP poll. Short writes must finish before changing networks.
    #[cfg(feature = "web")]
    fn take_http_rebind(&mut self, now: u32, has_client: bool) -> bool {
        if !has_client {
            self.wifi_phase.response_closed(now);
        }
        core::mem::take(&mut self.http_rebind)
    }
}

impl Default for IotState {
    fn default() -> Self {
        Self::new()
    }
}

static IOT_LOCK: Mutex<()> = Mutex::new(());
static IOT_STATE: SyncCell<IotState> = SyncCell::new(IotState::new());
static IOT_EVENTS: EventGroup = EventGroup::new(0);

/// Access shared device state from a task, initialization code, or the single SDK polling context.
/// Nested access fails with WouldBlock. ISR callers must use events and defer state changes.
pub fn try_with_iot_state<R>(f: impl FnOnce(&mut IotState) -> R) -> Result<R, KernelError> {
    if gienah_kernel::port::in_interrupt() {
        return Err(KernelError::NotInTaskContext);
    }
    let _guard = if gienah_kernel::current_task_id().is_some() {
        Some(IOT_LOCK.lock(Timeout::Never)?)
    } else {
        None
    };
    IOT_STATE.try_with(f).ok_or(KernelError::WouldBlock)
}

/// Compatibility wrapper. The callback must not call another operation which borrows IotState.
pub fn with_iot_state<R>(f: impl FnOnce(&mut IotState) -> R) -> R {
    try_with_iot_state(f).expect("IoT state access must be non-reentrant")
}

fn wake_network() {
    IOT_EVENTS.set_bits(EVT_NETWORK_WAKE);
}

/// HTTP, MQTT and OTA support. Link status is reported separately.
pub const fn enabled_services() -> (bool, bool, bool) {
    (
        cfg!(feature = "web"),
        cfg!(feature = "mqtt"),
        cfg!(feature = "ota"),
    )
}

/// Restore A/B settings, initialize the boot identity and start Wi-Fi provisioning.
pub fn init_iot_state() {
    let rnd = device::with_sys_control(|s| Ok(s.random_u32() ^ s.chip_id())).unwrap_or(0x8266_EE01)
        ^ tick_count();
    #[cfg(feature = "panel-link")]
    let rnd = rnd.max(1);
    #[cfg(feature = "panel-link")]
    panel::init(rnd);

    let loaded_cfg = load_or_init_config();

    with_iot_state(|st| {
        st.boot_id.clear();
        let _ = write!(st.boot_id, "boot-{:08x}", rnd);
        #[cfg(feature = "mqtt")]
        {
            st.mqtt_client_id.clear();
            let _ = write!(st.mqtt_client_id, "{}-{:08x}", config::DEVICE_ID, rnd);
            st.last_handled_cmd_id.clear();
        }
        #[cfg(feature = "web")]
        {
            st.session_active = false;
            st.failed_logins = 0;
            st.login_locked_until_ms = None;
            st.http_rebind = true;
            st.wifi_phase = provisioning::Phase::Idle;
        }
        st.page_visits = 0;
        st.mqtt_connected = false;
        st.restart_mqtt = false;
        st.pending_visit_publish = false;
        st.pending_status_publish = false;
        st.led = LedEffectController::new();
        st.probe = WifiProbeState::new();
        #[cfg(feature = "ota")]
        {
            st.ota = OtaManager::new();
        }
        #[cfg(all(feature = "ota", feature = "mqtt"))]
        {
            st.pending_ota_event = None;
        }

        match loaded_cfg {
            Ok(cfg) => {
                st.config = cfg;
                st.config_ready = true;
                kinfo!(
                    "[IoT] Flash config ready (seq={}, pwd_changed={}, broker={}:{})",
                    st.config.seq,
                    st.config.password_changed,
                    if st.config.mqtt_host_str().is_empty() {
                        "<unset>"
                    } else {
                        st.config.mqtt_host_str()
                    },
                    st.config.mqtt_port
                );
            }
            Err(()) => {
                st.config_ready = false;
                st.config = DeviceConfig::empty();
                kwarn!("[IoT] Flash config corrupt — admin login disabled (password NOT reset)");
            }
        }
    });

    let saved_wifi = with_iot_state(|st| {
        let mut s = FixedStr::<33>::new();
        let mut p = FixedStr::<65>::new();
        s.set_str(st.config.wifi_ssid_str());
        p.set_str(st.config.wifi_pass_str());
        (s, p)
    });

    let online = device::with_net(|net| Ok(net.station_status()))
        .ok()
        .filter(|s| s.connected);
    if let Some(cur) = online {
        kinfo!(
            "[IoT] Wi-Fi active IP={}.{}.{}.{} (RSSI={} dBm)",
            cur.ip[0],
            cur.ip[1],
            cur.ip[2],
            cur.ip[3],
            cur.rssi
        );
        return;
    }
    if !saved_wifi.0.as_str().is_empty()
        && device::with_net(|net| net.connect_ap(saved_wifi.0.as_str(), saved_wifi.1.as_str()))
            .is_ok()
    {
        kinfo!("[IoT] Wi-Fi association requested");
        #[cfg(feature = "web")]
        with_iot_state(|s| s.wifi_phase = provisioning::Phase::Joining(tick_count()));
        return;
    }
    #[cfg(feature = "web")]
    provisioning::start_portal(tick_count());
}

/// Sleep until a device command arrives or the next service poll is due.
pub fn wait_for_work() {
    let busy = with_iot_state(|st| {
        st.ota_busy() || st.probe.scanning_requested || st.probe.scan_in_progress()
    });
    let _ = IOT_EVENTS.wait_bits(
        EVT_NETWORK_WAKE,
        EventWaitMode::Any,
        true,
        Timeout::from_ms(if busy { 10 } else { 25 }),
    );
}

// HTTP and MQTT command tests now exercise the same application singleton.
// Give each test a fresh state and keep it exclusively until the test ends.
#[cfg(all(test, any(feature = "web", feature = "mqtt")))]
fn reset_test_state() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_iot_state(|state| *state = IotState::new());
    guard
}
