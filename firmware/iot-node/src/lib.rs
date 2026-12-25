//! IoT-node firmware composition.
//!
//! This module is exposed as `gienah_os::iot` for board integrations.
//! Product policy belongs here, and optional protocol/runtime modules live under service/.

#![no_std]

pub mod config;
pub mod diagnostics;
#[cfg(any(feature = "web", feature = "ota"))]
pub use gienah_service::http;
#[cfg(feature = "mqtt")]
pub use gienah_service::mqtt;
#[cfg(feature = "ota")]
pub use gienah_service::ota;
pub use gienah_service::{crypto, json};
#[cfg(feature = "web")]
#[path = "../assets/ui_assets.rs"]
pub mod ui_assets;

pub mod led_fx {
    pub use gienah_service::led_fx::LedMode;
    pub type LedEffectController =
        gienah_service::led_fx::LedEffectController<{ super::config::BOARD_LED_PIN }>;
}

pub mod wifi_probe {
    use core::fmt::Write;
    pub use gienah_service::wifi_probe::WifiProbeState;
    pub fn try_execute_scan_into_json(out: &mut dyn Write) -> Result<usize, gienah_hal::HalError> {
        gienah_service::wifi_probe::try_execute_scan_into_json(super::config::DEVICE_ID, out)
    }
    pub fn execute_scan_into_json(out: &mut dyn Write) -> Result<usize, ()> {
        try_execute_scan_into_json(out).map_err(|_| ())
    }
}

#[cfg(feature = "mqtt")]
mod commands;
#[cfg(feature = "web")]
mod http_runtime;
#[cfg(feature = "mqtt")]
mod mqtt_runtime;
#[cfg(feature = "web")]
mod provisioning;
mod runtime;
#[cfg(feature = "shell")]
#[path = "shell.rs"]
mod shell_command;
#[cfg(feature = "web")]
mod web;

#[cfg(feature = "mqtt")]
pub use self::commands::{process_mqtt_command, MqttCmdFlags};
pub use self::runtime::{init_iot_nonblocking, poll_iot_nonblocking, spawn_iot_suite};
#[cfg(feature = "web")]
pub use self::web::{handle_http_request, HttpAction};

#[cfg(any(feature = "shell", feature = "web"))]
use self::config::FIRMWARE_VERSION;
#[cfg(all(feature = "mqtt", feature = "ota"))]
use self::config::TOPIC_OTA_PROGRESS;
use self::config::{
    load_or_init_config, save_config, DeviceConfig, DEVICE_ID, FLASH_BUTTON_PIN, RESET_HOLD_MS,
};
#[cfg(feature = "web")]
use self::config::{
    try_random_salt_16, ADMIN_USER, BUILD_TIME, DEFAULT_PASSWORD, FIRMWARE_TAG, LOGIN_LOCK_MS,
    SESSION_LIFETIME_MS, SETUP_AP, SETUP_AP_PASSWORD,
};
#[cfg(feature = "mqtt")]
use self::config::{
    MQTT_RETRY_MS, MQTT_SYNC_MS, TOPIC_ACK, TOPIC_COMMANDS, TOPIC_DIAGNOSTICS, TOPIC_EVENTS,
    TOPIC_STATUS, TOPIC_VISITS, TOPIC_WIFI_SCAN,
};
#[cfg(feature = "web")]
use self::crypto::hex_encode_lower;
#[cfg(feature = "web")]
use self::http::{extract_cookie, extract_form_field, HttpMethod, ParsedHttpRequest};
use self::json::FixedStr;
#[cfg(feature = "mqtt")]
use self::json::{extract_json_bool, extract_json_i64, extract_json_str};
use self::led_fx::LedEffectController;
#[cfg(feature = "mqtt")]
use self::mqtt::MqttWill;
#[cfg(feature = "ota")]
use self::ota::{OtaManager, OtaStepEvent};
#[cfg(feature = "web")]
use self::ui_assets::{FlashAsset, UI_DASHBOARD_BODY_GZ, UI_LOGIN_BODY_GZ, UI_PASSWORD_BODY_GZ};
use self::wifi_probe::WifiProbeState;
use core::fmt::Write;
#[cfg(all(feature = "mqtt", any(feature = "shell", feature = "web")))]
use gienah_hal::parse_ipv4;
use gienah_hal::PinMode;
use gienah_kernel::{delay_ms, tick_count, KernelError, Mutex, Timeout};
use gienah_os_core::cell::SyncCell;
use gienah_os_core::{device, kinfo, kwarn, EventGroup, EventWaitMode};
#[cfg(feature = "shell")]
use gienah_service::shell;

const EVT_NETWORK_WAKE: u32 = 1 << 0;

pub struct IotState {
    pub config: DeviceConfig,
    pub config_ready: bool,
    pub boot_id: FixedStr<24>,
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
    pub last_handled_cmd_id: FixedStr<40>,
    pub led: LedEffectController,
    pub probe: WifiProbeState,
    #[cfg(feature = "ota")]
    pub ota: OtaManager,
}

impl IotState {
    const fn new() -> Self {
        Self {
            config: DeviceConfig::empty(),
            config_ready: false,
            boot_id: FixedStr::new(),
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
            last_handled_cmd_id: FixedStr::new(),
            led: LedEffectController::new(),
            probe: WifiProbeState::new(),
            #[cfg(feature = "ota")]
            ota: OtaManager::new(),
        }
    }

    #[cfg(any(
        feature = "shell",
        all(feature = "ota", feature = "mqtt"),
        feature = "web"
    ))]
    fn changing_network(&self) -> bool {
        #[cfg(feature = "web")]
        {
            self.wifi_phase.pending()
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

    /// Persist a proposed configuration before committing it to the live state.
    fn replace_config(&mut self, mut next: DeviceConfig) -> Result<(), ()> {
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

    #[cfg(feature = "web")]
    fn begin_session(&mut self, now_ms: u32) -> Result<(), ()> {
        let s1 = try_random_salt_16()?;
        let s2 = try_random_salt_16()?;
        let _ = hex_encode_lower(&s1, &mut self.session_token);
        let _ = hex_encode_lower(&s2, &mut self.csrf_token);
        self.session_since_ms = now_ms;
        self.session_active = true;
        Ok(())
    }

    #[cfg(feature = "web")]
    fn has_valid_session(&mut self, cookie_hdr: &str, now_ms: u32) -> bool {
        if !self.session_active || now_ms.wrapping_sub(self.session_since_ms) >= SESSION_LIFETIME_MS
        {
            self.session_active = false;
            return false;
        }
        let Some(cookie_tok) = extract_cookie(cookie_hdr, "ESPSESSID") else {
            return false;
        };
        cookie_tok
            .as_bytes()
            .try_into()
            .ok()
            .is_some_and(|token| crypto::constant_time_eq_32(token, &self.session_token))
    }

    #[cfg(feature = "web")]
    fn has_valid_csrf(&mut self, cookie_hdr: &str, csrf_hdr: &str, now_ms: u32) -> bool {
        self.has_valid_session(cookie_hdr, now_ms)
            && csrf_hdr
                .as_bytes()
                .try_into()
                .ok()
                .is_some_and(|token| crypto::constant_time_eq_32(token, &self.csrf_token))
    }
}

static IOT_LOCK: Mutex<()> = Mutex::new(());
static IOT_STATE: SyncCell<IotState> = SyncCell::new(IotState::new());
static IOT_EVENTS: EventGroup = EventGroup::new(0);

/// Access firmware state from a task, initialization code, or the single SDK polling context.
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

/// Reports the services selected by Cargo, without inspecting runtime network status.
pub const fn enabled_services() -> (bool, bool, bool) {
    (
        cfg!(feature = "web"),
        cfg!(feature = "mqtt"),
        cfg!(feature = "ota"),
    )
}

/// Initialize `IotState` (`bootId`, `mqttClientId`, Flash `DeviceConfig`, and Wi-Fi auto-connect / SoftAP portal).
pub fn init_iot_state() {
    let rnd = device::with_sys_control(|s| Ok(s.random_u32() ^ s.chip_id())).unwrap_or(0x8266_EE01)
        ^ tick_count();

    let loaded_cfg = load_or_init_config();

    with_iot_state(|st| {
        st.boot_id.clear();
        let _ = write!(st.boot_id, "boot-{:08x}", rnd);
        st.mqtt_client_id.clear();
        let _ = write!(st.mqtt_client_id, "{}-{:08x}", DEVICE_ID, rnd);
        #[cfg(feature = "web")]
        {
            st.session_active = false;
            st.failed_logins = 0;
            st.login_locked_until_ms = None;
        }
        st.page_visits = 0;
        #[cfg(feature = "web")]
        {
            st.http_rebind = true;
        }
        st.mqtt_connected = false;
        st.restart_mqtt = false;
        st.pending_visit_publish = false;
        st.pending_status_publish = false;
        st.last_handled_cmd_id.clear();
        st.led = LedEffectController::new();
        st.probe = WifiProbeState::new();
        #[cfg(feature = "ota")]
        {
            st.ota = OtaManager::new();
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
        #[cfg(feature = "web")]
        with_iot_state(|s| s.wifi_phase = provisioning::Phase::Idle);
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
