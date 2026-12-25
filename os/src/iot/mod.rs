//! Pure-Rust Migrated ESP8266 IoT Console, MQTT 3.1.1 Agent, LED Engine, Wi-Fi Probe & HTTP OTA
//! (`gienah_os::iot` — migrated from `esp8266-mqtt-demo` onto GienahOS 5-Layer Architecture).
//!
//! Decomposes the original monolithic Arduino `loop()` into isolated preemptive GienahOS tasks:
//! - `iot_led_fx`   (Prio 6): Deterministic 25 ms 6-mode LED & PWM breathing/SOS engine
//! - `iot_btn_rst`  (Prio 5): `GPIO0` (`FLASH`) 5-second hold + release Wi-Fi credential reset
//! - `iot_http`     (Prio 4): Port 80 Web Admin Console (`0 B` DRAM Flash-XIP Gzip UI + REST APIs)
//! - `iot_mqtt`     (Prio 4): Port 1883 MQTT 3.1.1 client, 7 uplink topics, 6 downlink commands,
//!                            2.4 GHz Wi-Fi AP probe & MD5-verified streaming HTTP OTA updater

pub mod config;
pub mod crypto;
pub mod diagnostics;
pub mod http;
pub mod json;
pub mod led_fx;
pub mod mqtt;
pub mod ota;
pub mod ui_assets;
pub mod wifi_probe;

use core::cell::UnsafeCell;
use core::fmt::Write;
use core::ptr;

use gienah_hal::{PinMode, SocketId};
use gienah_kernel::{delay_ms, tick_count, KernelError, Mutex, Timeout};

use crate::drivers::parse_ipv4;
use crate::{device, kinfo, kwarn, shell, EventGroup, EventWaitMode};

use self::config::{
    load_or_init_config, random_salt_16, save_config, DeviceConfig, ADMIN_USER, DEFAULT_PASSWORD,
    DEVICE_ID, FIRMWARE_TAG, FIRMWARE_VERSION, FLASH_BUTTON_PIN, LOGIN_LOCK_MS, MQTT_RETRY_MS,
    MQTT_SYNC_MS, RESET_HOLD_MS, SESSION_LIFETIME_MS, SETUP_AP, SETUP_AP_PASSWORD, TOPIC_ACK,
    TOPIC_COMMANDS, TOPIC_DIAGNOSTICS, TOPIC_EVENTS, TOPIC_OTA_PROGRESS, TOPIC_STATUS,
    TOPIC_VISITS, TOPIC_WIFI_SCAN, BUILD_TIME,
};
use self::crypto::hex_encode_lower;
use self::http::{
    extract_cookie, extract_form_field, try_parse_http_request, write_security_headers, HttpMethod,
    ParsedHttpRequest,
};
use self::json::{extract_json_bool, extract_json_i64, extract_json_str, FixedStr};
use self::led_fx::LedEffectController;
use self::mqtt::{
    encode_connect, encode_disconnect, encode_pingreq, encode_publish, encode_subscribe,
    parse_packet, InboundMqttPacket, MqttStreamAccum, MqttWill,
};
use self::ota::{OtaManager, OtaStepEvent};
use self::ui_assets::{
    FlashAsset, UI_DASHBOARD_BODY_GZ, UI_HEAD_GZ, UI_LOGIN_BODY_GZ, UI_PASSWORD_BODY_GZ,
};
use self::wifi_probe::{execute_scan_into_json, WifiProbeState};

const EVT_MQTT_WAKE: u32 = 1 << 0;

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

pub struct IotState {
    pub config: DeviceConfig,
    pub config_ready: bool,
    pub boot_id: FixedStr<24>,
    pub mqtt_client_id: FixedStr<40>,
    pub session_token: [u8; 32],
    pub csrf_token: [u8; 32],
    pub session_since_ms: u32,
    pub session_active: bool,
    pub failed_logins: u8,
    pub login_locked_until_ms: Option<u32>,
    pub page_visits: u32,
    pub mqtt_connected: bool,
    pub restart_mqtt: bool,
    pub pending_visit_publish: bool,
    pub pending_status_publish: bool,
    pub last_handled_cmd_id: FixedStr<40>,
    pub led: LedEffectController,
    pub probe: WifiProbeState,
    pub ota: OtaManager,
}

impl IotState {
    const fn new() -> Self {
        Self {
            config: DeviceConfig::empty(),
            config_ready: false,
            boot_id: FixedStr::new(),
            mqtt_client_id: FixedStr::new(),
            session_token: [0; 32],
            csrf_token: [0; 32],
            session_since_ms: 0,
            session_active: false,
            failed_logins: 0,
            login_locked_until_ms: None,
            page_visits: 0,
            mqtt_connected: false,
            restart_mqtt: false,
            pending_visit_publish: false,
            pending_status_publish: false,
            last_handled_cmd_id: FixedStr::new(),
            led: LedEffectController::new(),
            probe: WifiProbeState::new(),
            ota: OtaManager::new(),
        }
    }

    pub fn session_token_str(&self) -> &str {
        core::str::from_utf8(&self.session_token).unwrap_or("")
    }

    pub fn csrf_token_str(&self) -> &str {
        core::str::from_utf8(&self.csrf_token).unwrap_or("")
    }

    fn begin_session(&mut self, now_ms: u32) {
        let s1 = random_salt_16();
        let s2 = random_salt_16();
        let _ = hex_encode_lower(&s1, &mut self.session_token);
        let _ = hex_encode_lower(&s2, &mut self.csrf_token);
        self.session_since_ms = now_ms;
        self.session_active = true;
    }

    fn has_valid_session(&mut self, cookie_hdr: &str, now_ms: u32) -> bool {
        if !self.session_active
            || now_ms.wrapping_sub(self.session_since_ms) >= SESSION_LIFETIME_MS
        {
            self.session_active = false;
            return false;
        }
        let Some(cookie_tok) = extract_cookie(cookie_hdr, "ESPSESSID") else {
            return false;
        };
        cookie_tok.len() == 32 && cookie_tok.as_bytes() == &self.session_token
    }

    fn has_valid_csrf(&mut self, cookie_hdr: &str, csrf_hdr: &str, now_ms: u32) -> bool {
        self.has_valid_session(cookie_hdr, now_ms)
            && csrf_hdr.len() == 32
            && csrf_hdr.as_bytes() == &self.csrf_token
    }
}

static IOT_LOCK: Mutex<()> = Mutex::new(());
static IOT_STATE: SyncCell<IotState> = SyncCell(UnsafeCell::new(IotState::new()));
static IOT_EVENTS: EventGroup = EventGroup::new(0);

// Dedicated task-private static buffers so HTTP/MQTT tasks never allocate >1 KB arrays on stack!
static HTTP_RX_SCRATCH: SyncCell<[u8; 768]> = SyncCell(UnsafeCell::new([0; 768]));
static HTTP_HDR_SCRATCH: SyncCell<FixedStr<768>> = SyncCell(UnsafeCell::new(FixedStr::new()));
static HTTP_BODY_SCRATCH: SyncCell<FixedStr<704>> = SyncCell(UnsafeCell::new(FixedStr::new()));
static MQTT_TX_SCRATCH: SyncCell<[u8; 1280]> = SyncCell(UnsafeCell::new([0; 1280]));
static MQTT_PAYLOAD_SCRATCH: SyncCell<FixedStr<1152>> = SyncCell(UnsafeCell::new(FixedStr::new()));
static MQTT_RX_ACCUM: SyncCell<MqttStreamAccum<512>> =
    SyncCell(UnsafeCell::new(MqttStreamAccum::new()));
static MQTT_FRAME_SCRATCH: SyncCell<[u8; 512]> = SyncCell(UnsafeCell::new([0; 512]));
static MQTT_ACK_SCRATCH: SyncCell<FixedStr<320>> = SyncCell(UnsafeCell::new(FixedStr::new()));
static MQTT_EVT_SCRATCH: SyncCell<FixedStr<320>> = SyncCell(UnsafeCell::new(FixedStr::new()));

pub fn with_iot_state<R>(f: impl FnOnce(&mut IotState) -> R) -> R {
    if gienah_kernel::current_task_id().is_some() {
        let _g = IOT_LOCK.lock(Timeout::Never);
        unsafe { f(&mut *IOT_STATE.0.get()) }
    } else {
        unsafe { f(&mut *IOT_STATE.0.get()) }
    }
}

/// Initialize `IotState` (`bootId`, `mqttClientId`, Flash `DeviceConfig`, and Wi-Fi auto-connect / SoftAP portal).
pub fn init_iot_state() {
    let rnd = device::with_sys_control(|s| Ok(s.random_u32() ^ s.chip_id()))
        .unwrap_or(0x8266_EE01)
        ^ tick_count();

    let loaded_cfg = load_or_init_config();

    with_iot_state(|st| {
        st.boot_id.clear();
        let _ = write!(st.boot_id, "boot-{:08x}", rnd);
        st.mqtt_client_id.clear();
        let _ = write!(st.mqtt_client_id, "{}-{:08x}", DEVICE_ID, rnd);
        st.session_active = false;
        st.failed_logins = 0;
        st.login_locked_until_ms = None;
        st.page_visits = 0;
        st.mqtt_connected = false;
        st.restart_mqtt = false;
        st.pending_visit_publish = false;
        st.pending_status_publish = false;
        st.last_handled_cmd_id.clear();
        st.led = LedEffectController::new();
        st.probe = WifiProbeState::new();
        st.ota = OtaManager::new();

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
                kwarn!("[IoT] Flash config corrupt — admin login disabled (password NOT reset)");
            }
        }
    });

    // Bring up Wi-Fi via `net0` if attached:
    // 1. Keep pre-existing module association if already connected
    // 2. Otherwise connect using stored `DeviceConfig` Wi-Fi credentials if present
    // 3. Otherwise open fallback SoftAP `ESP8266-IoT-Setup` (`192.168.4.1`) & listen on HTTP `:80`
    let saved_wifi = with_iot_state(|st| {
        let mut s = FixedStr::<33>::new();
        let mut p = FixedStr::<65>::new();
        s.set_str(st.config.wifi_ssid_str());
        p.set_str(st.config.wifi_pass_str());
        (s, p)
    });

    let _ = device::with_net(|net| {
        let cur = net.station_status();
        if !cur.connected {
            if !saved_wifi.0.as_str().is_empty() {
                if let Ok(ip) = net.connect_ap(saved_wifi.0.as_str(), saved_wifi.1.as_str()) {
                    kinfo!(
                        "[IoT] Wi-Fi connected to '{}', IP={}.{}.{}.{}",
                        saved_wifi.0.as_str(),
                        ip[0],
                        ip[1],
                        ip[2],
                        ip[3]
                    );
                } else {
                    let _ = net.start_config_portal(SETUP_AP, SETUP_AP_PASSWORD);
                    kwarn!("[IoT] Saved Wi-Fi unreachable; started portal '{}'", SETUP_AP);
                }
            }
        } else {
            kinfo!(
                "[IoT] Wi-Fi active IP={}.{}.{}.{} (RSSI={} dBm)",
                cur.ip[0],
                cur.ip[1],
                cur.ip[2],
                cur.ip[3],
                cur.rssi
            );
        }
        let _ = net.tcp_listen(80);
        Ok(())
    });
}

// ============================================================================
// HTTP Web Admin Console & REST API Handler (`esp8266-test.ino` Routes Parity)
// ============================================================================

pub enum HttpAction {
    Json {
        status: u16,
        set_session_cookies: Option<([u8; 32], [u8; 32])>,
        clear_cookies: bool,
    },
    Redirect {
        location: &'static str,
    },
    Empty204,
    ServiceUnavailable503,
    HtmlPage {
        body_asset: &'static FlashAsset,
        plain_title: &'static str,
        csrf_cookie: Option<[u8; 32]>,
    },
}

/// Pure-Rust HTTP route processor writing any JSON response body into `body_out` (`0 B` return copy!).
#[inline(never)]
pub fn handle_http_request(
    req: &ParsedHttpRequest<'_>,
    now_ms: u32,
    body_out: &mut FixedStr<704>,
) -> HttpAction {
    body_out.clear();
    let station = device::with_net(|net| Ok(net.station_status()))
        .unwrap_or_else(|_| gienah_hal::WifiStationStatus::disconnected());

    let mut wake_mqtt = false;
    let action = with_iot_state(|st| match (req.method, req.path) {
        (HttpMethod::Get, "/favicon.ico") => HttpAction::Empty204,

        (HttpMethod::Get, "/login") => {
            if !st.config_ready {
                return HttpAction::ServiceUnavailable503;
            }
            if st.has_valid_session(req.cookie, now_ms) {
                let dest = if st.config.password_changed != 0 {
                    "/"
                } else {
                    "/change-password"
                };
                return HttpAction::Redirect { location: dest };
            }
            HttpAction::HtmlPage {
                body_asset: &UI_LOGIN_BODY_GZ,
                plain_title: "ESP8266 Login",
                csrf_cookie: None,
            }
        }

        (HttpMethod::Get, "/change-password") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return HttpAction::Redirect { location: "/login" };
            }
            HttpAction::HtmlPage {
                body_asset: &UI_PASSWORD_BODY_GZ,
                plain_title: "Change Admin Password",
                csrf_cookie: Some(st.csrf_token),
            }
        }

        (HttpMethod::Get, "/") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return HttpAction::Redirect { location: "/login" };
            }
            if st.config.password_changed == 0 {
                return HttpAction::Redirect {
                    location: "/change-password",
                };
            }
            st.page_visits = st.page_visits.wrapping_add(1);
            st.pending_visit_publish = true;
            wake_mqtt = true;
            HttpAction::HtmlPage {
                body_asset: &UI_DASHBOARD_BODY_GZ,
                plain_title: "ESP8266 IoT Console",
                csrf_cookie: Some(st.csrf_token),
            }
        }

        (HttpMethod::Get, "/api/status") | (HttpMethod::Get, "/status") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return json_err_into(body_out, 401, "请先登录");
            }
            if st.config.password_changed == 0 {
                return json_err_into(body_out, 403, "请先修改默认密码");
            }
            let m = diagnostics::collect_metrics();
            let _ = write!(
                body_out,
                "{{\"deviceId\":\"{}\",\"bootId\":\"{}\",\"count\":{},\"uptimeMs\":{},\
                 \"ip\":\"{}.{}.{}.{}\",\"wifiConnected\":{},\"rssi\":{},\
                 \"mqttConnected\":{},\"mqttHost\":\"{}\",\"mqttPort\":{},\
                 \"freeHeap\":{},\"maxFreeBlockSize\":{},\"heapFragmentation\":{},\
                 \"firmwareVersion\":\"{}\",\"firmwareTag\":\"{}\",\"buildTime\":\"{}\",\
                 \"sketchSize\":{},\"freeSketchSpace\":{},\"ledState\":\"{}\",\
                 \"otaStatus\":\"{}\",\"otaProgress\":{},\
                 \"wifiProbeEnabled\":{},\"wifiProbeInterval\":{},\"wifiScanCount\":{},\"wifiScanning\":{}}}",
                DEVICE_ID,
                st.boot_id.as_str(),
                st.page_visits,
                now_ms,
                station.ip[0],
                station.ip[1],
                station.ip[2],
                station.ip[3],
                if station.connected { "true" } else { "false" },
                station.rssi,
                if st.mqtt_connected { "true" } else { "false" },
                st.config.mqtt_host_str(),
                st.config.mqtt_port,
                m.free_heap,
                m.max_free_block,
                m.heap_frag,
                FIRMWARE_VERSION,
                FIRMWARE_TAG,
                BUILD_TIME,
                m.sketch_size,
                m.free_ota_space,
                st.led.state_name(),
                st.ota.last_status(),
                st.ota.last_progress(),
                if st.probe.periodic_enabled { "true" } else { "false" },
                st.probe.interval_sec(),
                st.probe.last_ap_count,
                if st.probe.scanning_requested { "true" } else { "false" }
            );
            HttpAction::Json {
                status: 200,
                set_session_cookies: None,
                clear_cookies: false,
            }
        }

        (HttpMethod::Get, "/health") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return json_err_into(body_out, 401, "请先登录");
            }
            if st.config.password_changed == 0 {
                return json_err_into(body_out, 403, "请先修改默认密码");
            }
            body_out.set_str(if station.connected {
                "{\"status\":\"UP\"}"
            } else {
                "{\"status\":\"DEGRADED\"}"
            });
            HttpAction::Json {
                status: 200,
                set_session_cookies: None,
                clear_cookies: false,
            }
        }

        (HttpMethod::Post, "/api/login") => {
            if !st.config_ready {
                return json_err_into(body_out, 503, "设备存储不可用");
            }
            if let Some(until) = st.login_locked_until_ms {
                if (until.wrapping_sub(now_ms) as i32) > 0 {
                    return json_err_into(body_out, 429, "登录失败次数过多，请一分钟后再试");
                }
                st.login_locked_until_ms = None;
            }
            let mut u_buf = [0u8; 32];
            let mut p_buf = [0u8; 72];
            let user = extract_form_field(req.body, "username", &mut u_buf).unwrap_or("");
            let pass = extract_form_field(req.body, "password", &mut p_buf).unwrap_or("");

            let ok = user == ADMIN_USER
                && !pass.is_empty()
                && pass.len() <= 64
                && st.config.verify_password(pass);
            p_buf.fill(0);
            if !ok {
                st.failed_logins = st.failed_logins.saturating_add(1);
                if st.failed_logins >= 5 {
                    st.failed_logins = 0;
                    st.login_locked_until_ms = Some(now_ms.wrapping_add(LOGIN_LOCK_MS));
                }
                return json_err_into(body_out, 401, "账号或密码不正确");
            }

            st.failed_logins = 0;
            st.login_locked_until_ms = None;
            st.begin_session(now_ms);

            body_out.set_str(if st.config.password_changed != 0 {
                "{\"redirect\":\"/\"}"
            } else {
                "{\"redirect\":\"/change-password\"}"
            });
            HttpAction::Json {
                status: 200,
                set_session_cookies: Some((st.session_token, st.csrf_token)),
                clear_cookies: false,
            }
        }

        (HttpMethod::Post, "/api/password") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return json_err_into(body_out, 401, "请先登录");
            }
            if !st.has_valid_csrf(req.cookie, req.csrf_token, now_ms) {
                return json_err_into(body_out, 403, "安全校验失败，请刷新页面");
            }
            let mut old_b = [0u8; 72];
            let mut new_b = [0u8; 72];
            let mut cfm_b = [0u8; 72];
            let old_p = extract_form_field(req.body, "old", &mut old_b).unwrap_or("");
            let new_p = extract_form_field(req.body, "newpass", &mut new_b).unwrap_or("");
            let cfm_p = extract_form_field(req.body, "confirm", &mut cfm_b).unwrap_or("");

            if !st.config.verify_password(old_p) {
                return json_err_into(body_out, 400, "当前密码错误");
            }
            if new_p.len() < 8 || new_p.len() > 64 || new_p == DEFAULT_PASSWORD {
                return json_err_into(body_out, 400, "新密码至少 8 位且不能使用默认密码（最多 64 字节）");
            }
            if new_p != cfm_p || new_p == old_p {
                return json_err_into(body_out, 400, "两次新密码不一致，或新旧密码相同");
            }

            let new_salt = random_salt_16();
            st.config.set_new_password(new_p, new_salt);
            old_b.fill(0);
            new_b.fill(0);
            cfm_b.fill(0);

            if save_config(&mut st.config).is_err() {
                return json_err_into(body_out, 500, "保存失败，请检查 Flash 存储");
            }
            if !st.config.mqtt_host_str().is_empty() {
                st.restart_mqtt = true;
                wake_mqtt = true;
            }
            kinfo!("[Auth] Admin password updated & persisted to Flash");
            json_ok_into(body_out)
        }

        (HttpMethod::Post, "/api/mqtt") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return json_err_into(body_out, 401, "请先登录");
            }
            if st.config.password_changed == 0 {
                return json_err_into(body_out, 403, "请先修改默认密码");
            }
            if !st.has_valid_csrf(req.cookie, req.csrf_token, now_ms) {
                return json_err_into(body_out, 403, "安全校验失败，请刷新页面");
            }
            let mut h_buf = [0u8; 24];
            let mut p_buf = [0u8; 12];
            let host = extract_form_field(req.body, "host", &mut h_buf)
                .unwrap_or("")
                .trim();
            let port_s = extract_form_field(req.body, "port", &mut p_buf)
                .unwrap_or("")
                .trim();

            let Some(ip) = parse_ipv4(host) else {
                return json_err_into(body_out, 400, "请输入有效的 MQTT 服务器 IPv4 地址");
            };
            if host.len() < 7 || host.len() > 15 || ip[0] == 0 || ip[0] == 127 || ip[0] >= 224 {
                return json_err_into(body_out, 400, "请输入有效的 MQTT 服务器 IPv4 地址");
            }
            let Ok(port_u32) = port_s.parse::<u32>() else {
                return json_err_into(body_out, 400, "端口必须在 1～65535 之间");
            };
            if port_u32 == 0 || port_u32 > 65_535 {
                return json_err_into(body_out, 400, "端口超出范围");
            }

            st.config.set_mqtt_host(host);
            st.config.mqtt_port = port_u32 as u16;
            if save_config(&mut st.config).is_err() {
                return json_err_into(body_out, 500, "保存失败，请检查 Flash 存储");
            }
            st.restart_mqtt = true;
            wake_mqtt = true;
            kinfo!("[MQTT] Broker saved: {}:{}", host, port_u32);
            json_ok_into(body_out)
        }

        (HttpMethod::Post, "/api/led") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return json_err_into(body_out, 401, "请先登录");
            }
            if st.config.password_changed == 0 {
                return json_err_into(body_out, 403, "请先修改默认密码");
            }
            if !st.has_valid_csrf(req.cookie, req.csrf_token, now_ms) {
                return json_err_into(body_out, 403, "安全校验失败，请刷新页面");
            }
            let mut a_buf = [0u8; 24];
            let act = extract_form_field(req.body, "action", &mut a_buf).unwrap_or("");
            if !st.led.set_by_action(act, 500, now_ms) {
                return json_err_into(body_out, 400, "不支持的 LED 指令");
            }
            st.pending_status_publish = true;
            wake_mqtt = true;
            let _ = write!(
                body_out,
                "{{\"ok\":true,\"ledState\":\"{}\"}}",
                st.led.state_name()
            );
            HttpAction::Json {
                status: 200,
                set_session_cookies: None,
                clear_cookies: false,
            }
        }

        (HttpMethod::Post, "/api/wifi/scan") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return json_err_into(body_out, 401, "请先登录");
            }
            if st.config.password_changed == 0 {
                return json_err_into(body_out, 403, "请先修改默认密码");
            }
            if !st.has_valid_csrf(req.cookie, req.csrf_token, now_ms) {
                return json_err_into(body_out, 403, "安全校验失败，请刷新页面");
            }
            if !st.probe.trigger_scan(station.connected) {
                return json_err_into(body_out, 409, "扫描正在进行或已暂停");
            }
            wake_mqtt = true;
            json_ok_into(body_out)
        }

        (HttpMethod::Post, "/api/logout") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return json_err_into(body_out, 401, "请先登录");
            }
            if !st.has_valid_csrf(req.cookie, req.csrf_token, now_ms) {
                return json_err_into(body_out, 403, "安全校验失败");
            }
            st.session_active = false;
            body_out.set_str("{\"ok\":true}");
            HttpAction::Json {
                status: 200,
                set_session_cookies: None,
                clear_cookies: true,
            }
        }

        _ => json_err_into(body_out, 404, "Not Found"),
    });

    if wake_mqtt {
        IOT_EVENTS.set_bits(EVT_MQTT_WAKE);
    }
    action
}

fn json_ok_into(body_out: &mut FixedStr<704>) -> HttpAction {
    body_out.set_str("{\"ok\":true}");
    HttpAction::Json {
        status: 200,
        set_session_cookies: None,
        clear_cookies: false,
    }
}

fn json_err_into(body_out: &mut FixedStr<704>, status: u16, msg: &str) -> HttpAction {
    let _ = write!(body_out, "{{\"error\":\"{}\"}}", msg);
    HttpAction::Json {
        status,
        set_session_cookies: None,
        clear_cookies: false,
    }
}

const fn http_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        204 => "No Content",
        303 => "See Other",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

fn send_flash_asset(sock: SocketId, asset: &FlashAsset) {
    let mut chunk = [0u8; 256];
    let mut off = 0usize;
    while off < asset.byte_len {
        let n = asset.read_chunk(off, &mut chunk);
        if n == 0 {
            break;
        }
        if device::with_net(|net| net.tcp_send(sock, &chunk[..n])).is_err() {
            break;
        }
        off += n;
    }
}

#[inline(never)]
fn send_http_action(
    sock: SocketId,
    action: &HttpAction,
    body_buf: &FixedStr<704>,
    accepts_gzip: bool,
    hdr: &mut FixedStr<768>,
) {
    hdr.clear();
    match action {
        HttpAction::Empty204 => {
            let _ = write!(hdr, "HTTP/1.1 204 No Content\r\n");
            write_security_headers(hdr);
            let _ = write!(hdr, "Content-Length: 0\r\n\r\n");
            let _ = device::with_net(|net| net.tcp_send(sock, hdr.as_bytes()));
        }
        HttpAction::ServiceUnavailable503 => {
            let msg = "设备存储不可用或配置损坏，请查看串口日志，避免自动重置密码。";
            let _ = write!(
                hdr,
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain; charset=utf-8\r\n"
            );
            write_security_headers(hdr);
            let _ = write!(hdr, "Content-Length: {}\r\n\r\n{}", msg.len(), msg);
            let _ = device::with_net(|net| net.tcp_send(sock, hdr.as_bytes()));
        }
        HttpAction::Redirect { location } => {
            let _ = write!(
                hdr,
                "HTTP/1.1 303 See Other\r\nLocation: {}\r\nContent-Type: text/plain\r\n",
                location
            );
            write_security_headers(hdr);
            let _ = write!(hdr, "Content-Length: 11\r\n\r\nRedirecting");
            let _ = device::with_net(|net| net.tcp_send(sock, hdr.as_bytes()));
        }
        HttpAction::Json {
            status,
            set_session_cookies,
            clear_cookies,
        } => {
            let _ = write!(
                hdr,
                "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\n",
                status,
                http_reason(*status)
            );
            write_security_headers(hdr);
            if let Some((sess, csrf)) = set_session_cookies {
                let ss = core::str::from_utf8(sess).unwrap_or("");
                let cs = core::str::from_utf8(csrf).unwrap_or("");
                let _ = write!(
                    hdr,
                    "Set-Cookie: ESPSESSID={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=3600\r\n\
                     Set-Cookie: GIENAH_CSRF={}; Path=/; SameSite=Strict; Max-Age=3600\r\n\
                     X-CSRF-Token: {}\r\n",
                    ss, cs, cs
                );
            } else if *clear_cookies {
                let _ = write!(
                    hdr,
                    "Set-Cookie: ESPSESSID=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0\r\n\
                     Set-Cookie: GIENAH_CSRF=; Path=/; SameSite=Strict; Max-Age=0\r\n"
                );
            }
            let _ = write!(hdr, "Content-Length: {}\r\n\r\n", body_buf.as_bytes().len());
            let _ = device::with_net(|net| {
                net.tcp_send(sock, hdr.as_bytes())?;
                net.tcp_send(sock, body_buf.as_bytes())
            });
        }
        HttpAction::HtmlPage {
            body_asset,
            plain_title,
            csrf_cookie,
        } => {
            let _ = write!(
                hdr,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n"
            );
            write_security_headers(hdr);
            if let Some(csrf) = csrf_cookie {
                let cs = core::str::from_utf8(csrf).unwrap_or("");
                let _ = write!(
                    hdr,
                    "Set-Cookie: GIENAH_CSRF={}; Path=/; SameSite=Strict; Max-Age=3600\r\n\
                     X-CSRF-Token: {}\r\n",
                    cs, cs
                );
            }
            if accepts_gzip {
                let total_gz = UI_HEAD_GZ.byte_len + body_asset.byte_len;
                let _ = write!(
                    hdr,
                    "Content-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
                    total_gz
                );
                if device::with_net(|net| net.tcp_send(sock, hdr.as_bytes())).is_ok() {
                    send_flash_asset(sock, &UI_HEAD_GZ);
                    send_flash_asset(sock, body_asset);
                }
            } else {
                let mut plain = FixedStr::<256>::new();
                let cs = csrf_cookie
                    .as_ref()
                    .and_then(|c| core::str::from_utf8(c).ok())
                    .unwrap_or("");
                let _ = write!(
                    plain,
                    "<!doctype html><html><head><meta name=\"csrf-token\" content=\"{}\"><title>{}</title></head><body><h1>{}</h1></body></html>",
                    cs, plain_title, plain_title
                );
                let _ = write!(hdr, "Content-Length: {}\r\n\r\n", plain.as_bytes().len());
                let _ = device::with_net(|net| {
                    net.tcp_send(sock, hdr.as_bytes())?;
                    net.tcp_send(sock, plain.as_bytes())
                });
            }
        }
    }
}

// ============================================================================
// MQTT Downlink Command Handler (`iot/devices/esp8266-001/commands`)
// ============================================================================

#[derive(Debug, Clone, Copy)]
pub struct MqttCmdFlags {
    pub publish_status: bool,
    pub has_event: bool,
    pub reboot_after: bool,
}

/// Process an incoming JSON command payload on `iot/devices/esp8266-001/commands`,
/// writing ACK/Event JSON into caller-provided buffers (`0 B` large struct return on stack!).
#[inline(never)]
pub fn process_mqtt_command(
    topic: &str,
    payload_bytes: &[u8],
    now_ms: u32,
    ack_out: &mut FixedStr<320>,
    evt_out: &mut FixedStr<320>,
) -> Option<MqttCmdFlags> {
    if topic != TOPIC_COMMANDS || payload_bytes.is_empty() || payload_bytes.len() >= 512 {
        return None;
    }
    let json_s = core::str::from_utf8(payload_bytes).ok()?;

    let mut cid_buf = [0u8; 40];
    let mut typ_buf = [0u8; 20];
    let command_id = extract_json_str(json_s, "commandId", &mut cid_buf)?;
    let cmd_type = extract_json_str(json_s, "type", &mut typ_buf)?;

    let station_connected = device::with_net(|n| Ok(n.station_status().connected)).unwrap_or(false);

    with_iot_state(|st| {
        if !st.last_handled_cmd_id.as_str().is_empty()
            && st.last_handled_cmd_id.as_str() == command_id
        {
            return None;
        }
        st.last_handled_cmd_id.set_str(command_id);

        ack_out.clear();
        evt_out.clear();
        let mut has_event = false;
        let mut publish_status = false;
        let mut reboot_after = false;

        match cmd_type {
            "LED" => {
                let mut act_b = [0u8; 16];
                let action = extract_json_str(json_s, "action", &mut act_b).unwrap_or("");
                let interval = extract_json_i64(json_s, "intervalMs", 1_000).max(100) as u32;
                let ok = st.led.set_by_action(action, interval, now_ms);
                let msg = if ok {
                    "LED effect updated"
                } else {
                    "Unsupported LED action"
                };
                diagnostics::build_ack_json(
                    ack_out,
                    command_id,
                    "LED",
                    ok,
                    st.led.state_name(),
                    msg,
                );
                if ok {
                    publish_status = true;
                    diagnostics::build_event_json(evt_out, "INFO", "LED", action);
                    has_event = true;
                }
            }
            "OTA" => {
                let mut ver_b = [0u8; 24];
                let mut url_b = [0u8; 160];
                let ver = extract_json_str(json_s, "version", &mut ver_b).unwrap_or("unknown");
                let url = extract_json_str(json_s, "url", &mut url_b).unwrap_or("");
                let sz = extract_json_i64(json_s, "size", 0).max(0) as u32;
                let ok = st.ota.schedule(command_id, ver, url, sz);
                if ok {
                    st.probe.pause_for_ota();
                }
                let msg = if ok {
                    "OTA scheduled"
                } else {
                    "OTA rejected or busy"
                };
                diagnostics::build_ack_json(
                    ack_out,
                    command_id,
                    "OTA",
                    ok,
                    st.led.state_name(),
                    msg,
                );
                diagnostics::build_event_json(
                    evt_out,
                    if ok { "INFO" } else { "WARN" },
                    "OTA",
                    if ok { ver } else { "OTA rejected" },
                );
                has_event = true;
            }
            "WIFI_SCAN" => {
                let ok = st.probe.trigger_scan(station_connected);
                let msg = if ok {
                    "Async scan started"
                } else {
                    "Scan busy or paused"
                };
                diagnostics::build_ack_json(
                    ack_out,
                    command_id,
                    "WIFI_SCAN",
                    ok,
                    st.led.state_name(),
                    msg,
                );
            }
            "WIFI_CONFIG" => {
                let enabled = extract_json_bool(json_s, "enabled", true);
                let iv_sec = extract_json_i64(json_s, "intervalSec", 60).max(15) as u32;
                st.probe.set_config(enabled, iv_sec, now_ms);
                diagnostics::build_ack_json(
                    ack_out,
                    command_id,
                    "WIFI_CONFIG",
                    true,
                    st.led.state_name(),
                    "Wi-Fi probe config updated",
                );
            }
            "SELF_TEST" => {
                let (ok, summary) =
                    diagnostics::run_self_test(station_connected, st.mqtt_connected);
                diagnostics::build_ack_json(
                    ack_out,
                    command_id,
                    "SELF_TEST",
                    ok,
                    st.led.state_name(),
                    summary.as_str(),
                );
                diagnostics::build_event_json(
                    evt_out,
                    if ok { "INFO" } else { "WARN" },
                    "SELF_TEST",
                    summary.as_str(),
                );
                has_event = true;
            }
            "REBOOT" => {
                diagnostics::build_ack_json(
                    ack_out,
                    command_id,
                    "REBOOT",
                    true,
                    st.led.state_name(),
                    "Rebooting device",
                );
                diagnostics::build_event_json(evt_out, "WARN", "REBOOT", "Remote reboot requested");
                has_event = true;
                reboot_after = true;
            }
            _ => {
                diagnostics::build_ack_json(
                    ack_out,
                    command_id,
                    cmd_type,
                    false,
                    st.led.state_name(),
                    "Unsupported command type",
                );
            }
        }

        Some(MqttCmdFlags {
            publish_status,
            has_event,
            reboot_after,
        })
    })
}

// ============================================================================
// Preemptive GienahOS RTOS Tasks (`iot_led_fx`, `iot_btn_rst`, `iot_http`, `iot_mqtt`)
// ============================================================================

fn led_fx_task(_arg: *mut ()) {
    let mut oled_tick = 0u32;
    loop {
        let now = tick_count();
        let (mode_name, visits, mqtt_ok) = with_iot_state(|st| {
            st.led.step(now);
            (st.led.state_name(), st.page_visits, st.mqtt_connected)
        });

        // Adaptive OLED Display Integration: if an I2C SSD1306 OLED is plugged in, show live IoT stats!
        oled_tick = oled_tick.wrapping_add(1);
        if oled_tick % 40 == 0 {
            let mut row = FixedStr::<22>::new();
            let _ = write!(
                row,
                "V:{} M:{} L:{}",
                visits,
                if mqtt_ok { "ON" } else { "--" },
                mode_name
            );
            let _ = device::with_display(|disp| disp.write_text(0, 4, row.as_str()));
        }

        delay_ms(25);
    }
}

fn flash_button_task(_arg: *mut ()) {
    let _ = device::with_gpio(|g| g.set_pin_mode(FLASH_BUTTON_PIN, PinMode::InputPullUp));
    let mut pressed = false;
    let mut pressed_since = 0u32;
    let mut reset_done = false;

    loop {
        let is_low = device::with_gpio(|g| g.read_pin(FLASH_BUTTON_PIN))
            .map(|high| !high)
            .unwrap_or(false);
        let now = tick_count();

        if is_low {
            if !pressed {
                pressed = true;
                pressed_since = now;
                reset_done = false;
            } else if !reset_done && now.wrapping_sub(pressed_since) >= RESET_HOLD_MS {
                reset_done = true;
                let _ = device::with_net(|net| net.clear_wifi_credentials());
                with_iot_state(|st| {
                    st.config.set_wifi_credentials("", "");
                    let _ = save_config(&mut st.config);
                });
                kwarn!("[WiFi] Cleared Wi-Fi credentials. Release FLASH button to reboot.");
            }
        } else if pressed {
            pressed = false;
            if reset_done {
                delay_ms(150);
                let _ = device::with_sys_control(|s| s.reboot());
            }
        }
        delay_ms(50);
    }
}

fn http_portal_task(_arg: *mut ()) {
    loop {
        let accepted = device::with_net(|net| net.tcp_accept()).unwrap_or(None);
        if let Some(sock) = accepted {
            unsafe {
                let rx_buf = &mut *HTTP_RX_SCRATCH.0.get();
                let hdr_buf = &mut *HTTP_HDR_SCRATCH.0.get();
                let mut total = 0usize;
                let start_ms = tick_count();

                while total < rx_buf.len() && tick_count().wrapping_sub(start_ms) < 1_500 {
                    let n = device::with_net(|net| net.tcp_recv(sock, &mut rx_buf[total..]))
                        .unwrap_or(0);
                    if n > 0 {
                        total += n;
                        if try_parse_http_request(&rx_buf[..total]).is_some() {
                            break;
                        }
                    } else {
                        delay_ms(5);
                    }
                }

                if let Some(req) = try_parse_http_request(&rx_buf[..total]) {
                    let body_buf = &mut *HTTP_BODY_SCRATCH.0.get();
                    let accepts_gz = req.accepts_gzip;
                    let action = handle_http_request(&req, tick_count(), body_buf);
                    send_http_action(sock, &action, body_buf, accepts_gz, hdr_buf);
                }
            }
            let _ = device::with_net(|net| net.tcp_close(sock));
        } else {
            delay_ms(20);
        }
    }
}

unsafe fn mqtt_send_publish(
    sock: SocketId,
    topic: &str,
    payload: &[u8],
    retain: bool,
    tx_buf: &mut [u8; 1280],
) -> bool {
    let Some(pkt_len) = encode_publish(topic, payload, retain, tx_buf) else {
        return false;
    };
    device::with_net(|net| net.tcp_send(sock, &tx_buf[..pkt_len])).is_ok()
}

#[inline(never)]
unsafe fn try_mqtt_connect_session(
    broker_host: &str,
    broker_port: u16,
    client_id: &str,
    boot_id: &str,
    rssi: i8,
) -> Option<SocketId> {
    let tx = &mut *MQTT_TX_SCRATCH.0.get();
    let accum = &mut *MQTT_RX_ACCUM.0.get();
    let frame_buf = &mut *MQTT_FRAME_SCRATCH.0.get();
    accum.clear();

    let mut will_pay = FixedStr::<96>::new();
    let _ = write!(will_pay, "{{\"deviceId\":\"{}\",\"online\":false}}", DEVICE_ID);
    let will = MqttWill {
        topic: TOPIC_STATUS,
        payload: will_pay.as_bytes(),
        qos: 1,
        retain: true,
    };
    let conn_len = encode_connect(client_id, 20, Some(will), tx)?;
    let sock = device::with_net(|net| net.tcp_connect(broker_host, broker_port)).ok()?;

    if device::with_net(|net| net.tcp_send(sock, &tx[..conn_len])).is_err() {
        let _ = device::with_net(|net| net.tcp_close(sock));
        return None;
    }

    let wait_t0 = tick_count();
    let mut accepted = false;
    while tick_count().wrapping_sub(wait_t0) < 800 {
        let mut chunk = [0u8; 96];
        let n = device::with_net(|net| net.tcp_recv(sock, &mut chunk)).unwrap_or(0);
        if n > 0 {
            accum.push(&chunk[..n]);
            if let Ok(Some(frame)) = accum.next_frame(frame_buf) {
                if let Ok(InboundMqttPacket::ConnAck { return_code: 0 }) = parse_packet(frame) {
                    accepted = true;
                }
                break;
            }
        } else {
            delay_ms(10);
        }
    }

    if !accepted {
        let _ = device::with_net(|net| net.tcp_close(sock));
        return None;
    }

    if let Some(sub_len) = encode_subscribe(1, TOPIC_COMMANDS, 0, tx) {
        let _ = device::with_net(|net| net.tcp_send(sock, &tx[..sub_len]));
    }

    let (led_name, visits) = with_iot_state(|st| {
        st.mqtt_connected = true;
        st.pending_visit_publish = false;
        st.pending_status_publish = false;
        (st.led.state_name(), st.page_visits)
    });

    let pay = &mut *MQTT_PAYLOAD_SCRATCH.0.get();
    pay.clear();
    diagnostics::build_device_status_json(pay, true, boot_id, led_name, rssi);
    let _ = mqtt_send_publish(sock, TOPIC_STATUS, pay.as_bytes(), true, tx);

    pay.clear();
    diagnostics::build_diagnostics_json(pay, boot_id, led_name, rssi);
    let _ = mqtt_send_publish(sock, TOPIC_DIAGNOSTICS, pay.as_bytes(), false, tx);

    pay.clear();
    diagnostics::build_visit_json(pay, boot_id, visits, "/sync");
    let _ = mqtt_send_publish(sock, TOPIC_VISITS, pay.as_bytes(), false, tx);

    pay.clear();
    diagnostics::build_event_json(pay, "INFO", "MQTT", "Connected to broker");
    let _ = mqtt_send_publish(sock, TOPIC_EVENTS, pay.as_bytes(), false, tx);

    kinfo!(
        "[MQTT] Connected to {}:{} & subscribed {}",
        broker_host,
        broker_port,
        TOPIC_COMMANDS
    );
    Some(sock)
}

#[inline(never)]
unsafe fn pump_mqtt_inbound(sock: SocketId, boot_id: &str, rssi: i8) {
    let tx = &mut *MQTT_TX_SCRATCH.0.get();
    let pay = &mut *MQTT_PAYLOAD_SCRATCH.0.get();
    let accum = &mut *MQTT_RX_ACCUM.0.get();
    let frame_buf = &mut *MQTT_FRAME_SCRATCH.0.get();
    let ack_buf = &mut *MQTT_ACK_SCRATCH.0.get();
    let evt_buf = &mut *MQTT_EVT_SCRATCH.0.get();

    let mut rx_chunk = [0u8; 128];
    let n = device::with_net(|net| net.tcp_recv(sock, &mut rx_chunk)).unwrap_or(0);
    if n == 0 {
        return;
    }
    accum.push(&rx_chunk[..n]);
    while let Ok(Some(frame)) = accum.next_frame(frame_buf) {
        if let Ok(InboundMqttPacket::Publish { topic, payload }) = parse_packet(frame) {
            if let Some(flags) =
                process_mqtt_command(topic, payload, tick_count(), ack_buf, evt_buf)
            {
                let _ = mqtt_send_publish(sock, TOPIC_ACK, ack_buf.as_bytes(), false, tx);
                if flags.publish_status {
                    let led_name = with_iot_state(|st| st.led.state_name());
                    pay.clear();
                    diagnostics::build_device_status_json(pay, true, boot_id, led_name, rssi);
                    let _ = mqtt_send_publish(sock, TOPIC_STATUS, pay.as_bytes(), true, tx);
                }
                if flags.has_event {
                    let _ = mqtt_send_publish(sock, TOPIC_EVENTS, evt_buf.as_bytes(), false, tx);
                }
                if flags.reboot_after {
                    delay_ms(200);
                    let _ = device::with_sys_control(|s| s.reboot());
                }
            }
        }
    }
}

fn mqtt_iot_task(_arg: *mut ()) {
    let mut mqtt_sock: Option<SocketId> = None;
    let mut last_connect_attempt = tick_count().wrapping_sub(MQTT_RETRY_MS);
    let mut last_sync_ms = tick_count();
    let mut last_ping_ms = tick_count();

    loop {
        let wait_ms = if with_iot_state(|st| st.ota.is_busy()) {
            10
        } else {
            40
        };
        let _ = IOT_EVENTS.wait_bits(
            EVT_MQTT_WAKE,
            EventWaitMode::Any,
            true,
            Timeout::from_ms(wait_ms),
        );
        let now = tick_count();

        let (cfg_ready, pwd_changed, broker_host, broker_port, do_restart, client_id, boot_id) =
            with_iot_state(|st| {
                let mut host = FixedStr::<16>::new();
                host.set_str(st.config.mqtt_host_str());
                let r = st.restart_mqtt;
                st.restart_mqtt = false;
                (
                    st.config_ready,
                    st.config.password_changed != 0,
                    host,
                    st.config.mqtt_port,
                    r,
                    st.mqtt_client_id,
                    st.boot_id,
                )
            });

        if do_restart {
            if let Some(s) = mqtt_sock.take() {
                let disc = encode_disconnect();
                let _ = device::with_net(|net| {
                    let _ = net.tcp_send(s, &disc);
                    net.tcp_close(s)
                });
            }
            with_iot_state(|st| st.mqtt_connected = false);
            last_connect_attempt = now.wrapping_sub(MQTT_RETRY_MS);
        }

        // Step non-blocking HTTP OTA state machine
        let ota_evt = with_iot_state(|st| {
            let e = st.ota.step(now);
            if !st.ota.is_busy() && st.probe.paused_for_ota {
                st.probe.resume_after_ota(now);
            }
            e
        });

        if let Some(s) = mqtt_sock {
            if !device::with_net(|net| Ok(net.tcp_is_connected(s))).unwrap_or(false) {
                let _ = device::with_net(|net| net.tcp_close(s));
                mqtt_sock = None;
                with_iot_state(|st| st.mqtt_connected = false);
            }
        }

        match &ota_evt {
            OtaStepEvent::Progress {
                command_id,
                status,
                progress,
                message,
            } => {
                if let Some(s) = mqtt_sock {
                    unsafe {
                        let tx = &mut *MQTT_TX_SCRATCH.0.get();
                        let pay = &mut *MQTT_PAYLOAD_SCRATCH.0.get();
                        pay.clear();
                        diagnostics::build_ota_progress_json(
                            pay,
                            command_id.as_str(),
                            status,
                            *progress,
                            message.as_str(),
                        );
                        let _ = mqtt_send_publish(s, TOPIC_OTA_PROGRESS, pay.as_bytes(), false, tx);
                    }
                }
            }
            OtaStepEvent::TriggerReboot {
                ota_offset,
                image_size,
            } => {
                kinfo!(
                    "[OTA] Firmware verified ({} B @ 0x{:06X}), arming eboot & rebooting!",
                    image_size,
                    ota_offset
                );
                let _ = device::with_sys_control(|sys| {
                    sys.apply_ota_and_reboot(*ota_offset, *image_size)
                });
            }
            OtaStepEvent::None => {}
        }

        let station = device::with_net(|net| Ok(net.station_status()))
            .unwrap_or_else(|_| gienah_hal::WifiStationStatus::disconnected());

        if !cfg_ready || broker_host.as_str().is_empty() || !station.connected {
            let _ = pwd_changed;
            continue;
        }

        if mqtt_sock.is_none() {
            if now.wrapping_sub(last_connect_attempt) < MQTT_RETRY_MS {
                continue;
            }
            last_connect_attempt = now;
            if let Some(sock) = unsafe {
                try_mqtt_connect_session(
                    broker_host.as_str(),
                    broker_port,
                    client_id.as_str(),
                    boot_id.as_str(),
                    station.rssi,
                )
            } {
                mqtt_sock = Some(sock);
                last_sync_ms = tick_count();
                last_ping_ms = tick_count();
            }
        }

        let Some(sock) = mqtt_sock else {
            continue;
        };

        let now = tick_count();
        unsafe {
            pump_mqtt_inbound(sock, boot_id.as_str(), station.rssi);

            let tx = &mut *MQTT_TX_SCRATCH.0.get();
            let pay = &mut *MQTT_PAYLOAD_SCRATCH.0.get();

            let (do_visit, do_status, visits, led_name, do_scan, ota_busy) = with_iot_state(|st| {
                let v = st.pending_visit_publish;
                st.pending_visit_publish = false;
                let s = st.pending_status_publish;
                st.pending_status_publish = false;
                let scan = st.probe.should_run_now(station.connected, now);
                (
                    v,
                    s,
                    st.page_visits,
                    st.led.state_name(),
                    scan,
                    st.ota.is_busy(),
                )
            });

            if do_visit {
                pay.clear();
                diagnostics::build_visit_json(pay, boot_id.as_str(), visits, "/");
                if mqtt_send_publish(sock, TOPIC_VISITS, pay.as_bytes(), false, tx) {
                    last_sync_ms = now;
                }
            }

            if do_status {
                pay.clear();
                diagnostics::build_device_status_json(
                    pay,
                    true,
                    boot_id.as_str(),
                    led_name,
                    station.rssi,
                );
                let _ = mqtt_send_publish(sock, TOPIC_STATUS, pay.as_bytes(), true, tx);
            }

            if do_scan {
                pay.clear();
                if let Ok(found) = execute_scan_into_json(pay) {
                    with_iot_state(|st| st.probe.last_ap_count = found as i32);
                    let _ = mqtt_send_publish(sock, TOPIC_WIFI_SCAN, pay.as_bytes(), false, tx);
                }
            }

            if !ota_busy && (now.wrapping_sub(last_sync_ms) as i32) >= (MQTT_SYNC_MS as i32) {
                last_sync_ms = now;
                pay.clear();
                diagnostics::build_visit_json(pay, boot_id.as_str(), visits, "/sync");
                let _ = mqtt_send_publish(sock, TOPIC_VISITS, pay.as_bytes(), false, tx);

                pay.clear();
                diagnostics::build_diagnostics_json(pay, boot_id.as_str(), led_name, station.rssi);
                let _ = mqtt_send_publish(sock, TOPIC_DIAGNOSTICS, pay.as_bytes(), false, tx);
            }

            if (now.wrapping_sub(last_ping_ms) as i32) >= 12_000 {
                last_ping_ms = now;
                let ping = encode_pingreq();
                let _ = device::with_net(|net| net.tcp_send(sock, &ping));
            }
        }
    }
}

// ============================================================================
// Interactive GienahOS UART Shell `iot` Command
// ============================================================================

fn split_word(s: &str) -> (&str, &str) {
    let s = s.trim();
    match s.find(' ') {
        Some(i) => (&s[..i], s[i + 1..].trim()),
        None => (s, ""),
    }
}

fn cmd_iot(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_word(args);
    match sub {
        "" | "status" => {
            let station = device::with_net(|n| Ok(n.station_status()))
                .unwrap_or_else(|_| gienah_hal::WifiStationStatus::disconnected());
            with_iot_state(|st| {
                let _ = writeln!(
                    out,
                    "IoT Console [{} | {}]: boot={} visits={} pwd_changed={}",
                    DEVICE_ID,
                    FIRMWARE_VERSION,
                    st.boot_id.as_str(),
                    st.page_visits,
                    st.config.password_changed != 0
                );
                let _ = writeln!(
                    out,
                    "  Wi-Fi : connected={} ip={}.{}.{}.{} ssid='{}' rssi={}dBm",
                    station.connected,
                    station.ip[0],
                    station.ip[1],
                    station.ip[2],
                    station.ip[3],
                    station.ssid_str(),
                    station.rssi
                );
                let _ = writeln!(
                    out,
                    "  MQTT  : connected={} broker='{}:{}' | LED={} | OTA={}({}%) | APs={}",
                    st.mqtt_connected,
                    st.config.mqtt_host_str(),
                    st.config.mqtt_port,
                    st.led.state_name(),
                    st.ota.last_status(),
                    st.ota.last_progress(),
                    st.probe.last_ap_count
                );
            });
        }
        "wifi" => {
            let (ssid, pass) = split_word(rest);
            if ssid.is_empty() {
                let _ = writeln!(out, "Usage: iot wifi <ssid> <password>");
                return;
            }
            match device::with_net(|net| {
                let ip = net.connect_ap(ssid, pass)?;
                let _ = net.tcp_listen(80);
                Ok(ip)
            }) {
                Ok(ip) => {
                    with_iot_state(|st| {
                        st.config.set_wifi_credentials(ssid, pass);
                        let _ = save_config(&mut st.config);
                        st.restart_mqtt = true;
                    });
                    IOT_EVENTS.set_bits(EVT_MQTT_WAKE);
                    let _ = writeln!(
                        out,
                        "IoT Wi-Fi provisioned: '{}' IP={}.{}.{}.{}",
                        ssid, ip[0], ip[1], ip[2], ip[3]
                    );
                }
                Err(e) => {
                    let _ = writeln!(out, "IoT Wi-Fi connect failed: {:?}", e);
                }
            }
        }
        "mqtt" => {
            let (host, port_s) = split_word(rest);
            let port = if port_s.is_empty() {
                1883u16
            } else {
                port_s.parse::<u16>().unwrap_or(0)
            };
            let Some(ip) = parse_ipv4(host) else {
                let _ = writeln!(out, "Usage: iot mqtt <ipv4> [port]");
                return;
            };
            if ip[0] == 0 || ip[0] == 127 || ip[0] >= 224 || port == 0 {
                let _ = writeln!(out, "Invalid MQTT broker IPv4 or port");
                return;
            }
            let saved = with_iot_state(|st| {
                let mut next = st.config;
                next.set_mqtt_host(host);
                next.mqtt_port = port;
                if save_config(&mut next).is_ok() {
                    st.config = next;
                    st.restart_mqtt = true;
                    true
                } else {
                    false
                }
            });
            if saved {
                IOT_EVENTS.set_bits(EVT_MQTT_WAKE);
                let _ = writeln!(out, "IoT MQTT broker saved: {}:{}", host, port);
            } else {
                let _ = writeln!(out, "Failed to persist MQTT config to Flash");
            }
        }
        "led" => {
            let ok = with_iot_state(|st| {
                let changed = st.led.set_by_action(rest, 500, tick_count());
                if changed {
                    st.pending_status_publish = true;
                }
                changed
            });
            if ok {
                IOT_EVENTS.set_bits(EVT_MQTT_WAKE);
                let name = with_iot_state(|st| st.led.state_name());
                let _ = writeln!(out, "IoT LED mode => {}", name);
            } else {
                let _ = writeln!(
                    out,
                    "Usage: iot led <ON|OFF|SLOW_BLINK|FAST_BLINK|BREATHE|SOS>"
                );
            }
        }
        "visit" => {
            let count = with_iot_state(|st| {
                st.page_visits = st.page_visits.wrapping_add(1);
                st.pending_visit_publish = true;
                st.page_visits
            });
            IOT_EVENTS.set_bits(EVT_MQTT_WAKE);
            let _ = writeln!(out, "IoT visit recorded: count={}", count);
        }
        "scan" => {
            let _ = write!(out, "Wi-Fi Probe JSON: ");
            match execute_scan_into_json(out) {
                Ok(n) => {
                    let _ = writeln!(out, "\nWi-Fi Probe found {} AP(s)", n);
                    with_iot_state(|st| {
                        st.probe.last_ap_count = n as i32;
                        st.probe.scanning_requested = true;
                    });
                    IOT_EVENTS.set_bits(EVT_MQTT_WAKE);
                }
                Err(()) => {
                    let _ = writeln!(out, "[net0] Wi-Fi scan unavailable (module offline)");
                }
            }
        }
        "selftest" => {
            let wifi_ok = device::with_net(|n| Ok(n.station_status().connected)).unwrap_or(false);
            let mqtt_ok = with_iot_state(|st| st.mqtt_connected);
            let (ok, summary) = diagnostics::run_self_test(wifi_ok, mqtt_ok);
            let _ = writeln!(
                out,
                "SELF_TEST [{}]: {}",
                if ok { "PASS" } else { "WARN" },
                summary.as_str()
            );
        }
        "reset-wifi" => {
            let _ = device::with_net(|n| n.clear_wifi_credentials());
            with_iot_state(|st| {
                st.config.set_wifi_credentials("", "");
                let _ = save_config(&mut st.config);
            });
            let _ = writeln!(out, "Cleared stored Wi-Fi credentials");
        }
        _ => {
            let _ = writeln!(
                out,
                "Usage: iot [status | wifi <ssid> <pass> | mqtt <ip> [port] | led <mode> | visit | scan | selftest | reset-wifi]"
            );
        }
    }
}

/// Initialize the migrated IoT Console subsystem and spawn its 4 preemptive RTOS tasks + Shell CLI!
#[cfg(feature = "alloc")]
pub fn spawn_iot_suite() -> Result<(), KernelError> {
    init_iot_state();
    shell::register_command(
        "iot",
        "Control Web/MQTT IoT Console (status/wifi/mqtt/led/scan/selftest)",
        cmd_iot,
    )?;

    gienah_kernel::spawn("iot_led_fx", 6, 896, led_fx_task, ptr::null_mut())?;
    gienah_kernel::spawn("iot_btn_rst", 5, 768, flash_button_task, ptr::null_mut())?;
    gienah_kernel::spawn("iot_http", 4, 2304, http_portal_task, ptr::null_mut())?;
    gienah_kernel::spawn("iot_mqtt", 4, 2688, mqtt_iot_task, ptr::null_mut())?;
    Ok(())
}

// ============================================================================
// Non-Blocking Tick Driver (`sdk-hosted` Onboard ESP8266 RF + lwIP2 Mode)
// ============================================================================

#[derive(Clone, Copy)]
enum NbMqttPhase {
    Disconnected,
    ConnectingTcp { sock: SocketId, since_ms: u32 },
    WaitingConnAck { sock: SocketId, since_ms: u32 },
    Connected { sock: SocketId },
}

struct NbIotRuntime {
    wifi_was_connected: bool,
    last_logged_ip: [u8; 4],
    oled_tick: u32,
    btn_pressed: bool,
    btn_pressed_since: u32,
    btn_reset_done: bool,
    btn_reboot_at: Option<u32>,
    http_sock: Option<SocketId>,
    http_rx_len: usize,
    http_since_ms: u32,
    mqtt_phase: NbMqttPhase,
    last_connect_attempt: u32,
    last_sync_ms: u32,
    last_ping_ms: u32,
}

impl NbIotRuntime {
    const fn new() -> Self {
        Self {
            wifi_was_connected: false,
            last_logged_ip: [0; 4],
            oled_tick: 0,
            btn_pressed: false,
            btn_pressed_since: 0,
            btn_reset_done: false,
            btn_reboot_at: None,
            http_sock: None,
            http_rx_len: 0,
            http_since_ms: 0,
            mqtt_phase: NbMqttPhase::Disconnected,
            last_connect_attempt: 0,
            last_sync_ms: 0,
            last_ping_ms: 0,
        }
    }
}

static NB_IOT_RT: SyncCell<NbIotRuntime> = SyncCell(UnsafeCell::new(NbIotRuntime::new()));

/// Initialize `IotState`, register the `iot` UART Shell CLI, and optionally seed default Wi-Fi / MQTT
/// credentials (e.g. from `.env`) into A/B Flash `DeviceConfig` when unset or updated.
pub fn init_iot_nonblocking(
    default_ssid: &str,
    default_pass: &str,
    default_mqtt_host: &str,
    default_mqtt_port: u16,
) {
    let _ = device::with_gpio(|g| g.set_pin_mode(FLASH_BUTTON_PIN, PinMode::InputPullUp));
    let _ = shell::register_command(
        "iot",
        "Control Web/MQTT IoT Console (status/wifi/mqtt/led/scan/selftest)",
        cmd_iot,
    );

    // Pre-load config first, then seed `.env` Wi-Fi / default MQTT broker if needed before Wi-Fi starts
    let loaded = load_or_init_config();
    if let Ok(mut cfg) = loaded {
        let mut dirty = false;
        if !default_ssid.is_empty()
            && (cfg.wifi_ssid_str() != default_ssid || cfg.wifi_pass_str() != default_pass)
        {
            cfg.set_wifi_credentials(default_ssid, default_pass);
            dirty = true;
        }
        if !default_mqtt_host.is_empty() && cfg.mqtt_host_str().is_empty() {
            cfg.set_mqtt_host(default_mqtt_host);
            cfg.mqtt_port = if default_mqtt_port == 0 {
                1883
            } else {
                default_mqtt_port
            };
            dirty = true;
        }
        if dirty {
            let _ = save_config(&mut cfg);
        }
    }

    init_iot_state();

    unsafe {
        let rt = &mut *NB_IOT_RT.0.get();
        *rt = NbIotRuntime::new();
        rt.last_connect_attempt = 0u32.wrapping_sub(MQTT_RETRY_MS);
    }
}

/// Non-blocking (< 1 ms) periodic IoT & Web/MQTT/LED step for event-driven onboard Wi-Fi runtimes.
pub fn poll_iot_nonblocking(now_ms: u32) {
    gienah_kernel::set_external_tick_count(now_ms);
    unsafe {
        let rt = &mut *NB_IOT_RT.0.get();

        // 1. 6-mode onboard LED + hardware Sigma-Delta PWM breathing + optional I2C OLED
        let (mode_name, visits, mqtt_ok) = with_iot_state(|st| {
            st.led.step(now_ms);
            (st.led.state_name(), st.page_visits, st.mqtt_connected)
        });
        rt.oled_tick = rt.oled_tick.wrapping_add(1);
        if rt.oled_tick % 40 == 0 {
            let mut row = FixedStr::<22>::new();
            let _ = write!(
                row,
                "V:{} M:{} L:{}",
                visits,
                if mqtt_ok { "ON" } else { "--" },
                mode_name
            );
            let _ = device::with_display(|disp| disp.write_text(0, 4, row.as_str()));
        }

        // 2. GPIO0 (`FLASH` button) 5-second hold + release Wi-Fi credential reset
        if let Some(at_ms) = rt.btn_reboot_at {
            if (now_ms.wrapping_sub(at_ms) as i32) >= 0 {
                rt.btn_reboot_at = None;
                let _ = device::with_sys_control(|s| s.reboot());
                return;
            }
        }
        let is_low = device::with_gpio(|g| g.read_pin(FLASH_BUTTON_PIN))
            .map(|high| !high)
            .unwrap_or(false);
        if is_low {
            if !rt.btn_pressed {
                rt.btn_pressed = true;
                rt.btn_pressed_since = now_ms;
                rt.btn_reset_done = false;
            } else if !rt.btn_reset_done
                && now_ms.wrapping_sub(rt.btn_pressed_since) >= RESET_HOLD_MS
            {
                rt.btn_reset_done = true;
                let _ = device::with_net(|net| net.clear_wifi_credentials());
                with_iot_state(|st| {
                    st.config.set_wifi_credentials("", "");
                    let _ = save_config(&mut st.config);
                });
                kwarn!("[WiFi] Cleared Wi-Fi credentials. Release FLASH button to reboot.");
            }
        } else if rt.btn_pressed {
            rt.btn_pressed = false;
            if rt.btn_reset_done {
                rt.btn_reboot_at = Some(now_ms.wrapping_add(150));
            }
        }

        // 3. Track live Wi-Fi DHCP link transitions
        let station = device::with_net(|net| Ok(net.station_status()))
            .unwrap_or_else(|_| gienah_hal::WifiStationStatus::disconnected());
        if station.connected && (!rt.wifi_was_connected || rt.last_logged_ip != station.ip) {
            rt.wifi_was_connected = true;
            rt.last_logged_ip = station.ip;
            let _ = device::with_net(|net| net.tcp_listen(80));
            kinfo!(
                "[WiFi] Connected to '{}' | IP={}.{}.{}.{} | RSSI={} dBm",
                station.ssid_str(),
                station.ip[0],
                station.ip[1],
                station.ip[2],
                station.ip[3],
                station.rssi
            );
            // Trigger immediate MQTT connection attempt once IP is acquired!
            rt.last_connect_attempt = now_ms.wrapping_sub(MQTT_RETRY_MS);
        } else if !station.connected && rt.wifi_was_connected {
            rt.wifi_was_connected = false;
            kwarn!("[WiFi] Link lost, waiting for automatic reconnection...");
        }

        // 4. Non-blocking HTTP `:80` Web Admin Console & REST APIs
        if rt.http_sock.is_none() {
            if let Ok(Some(sock)) = device::with_net(|net| net.tcp_accept()) {
                rt.http_sock = Some(sock);
                rt.http_rx_len = 0;
                rt.http_since_ms = now_ms;
            }
        }
        if let Some(sock) = rt.http_sock {
            let rx_buf = &mut *HTTP_RX_SCRATCH.0.get();
            if rt.http_rx_len < rx_buf.len() {
                let n = device::with_net(|net| net.tcp_recv(sock, &mut rx_buf[rt.http_rx_len..]))
                    .unwrap_or(0);
                rt.http_rx_len += n;
            }
            let parsed = try_parse_http_request(&rx_buf[..rt.http_rx_len]);
            let timed_out = now_ms.wrapping_sub(rt.http_since_ms) >= 1_800;
            let closed = !device::with_net(|net| Ok(net.tcp_is_connected(sock))).unwrap_or(false)
                && rt.http_rx_len == 0;
            if let Some(req) = parsed {
                let hdr_buf = &mut *HTTP_HDR_SCRATCH.0.get();
                let body_buf = &mut *HTTP_BODY_SCRATCH.0.get();
                let accepts_gz = req.accepts_gzip;
                let action = handle_http_request(&req, now_ms, body_buf);
                send_http_action(sock, &action, body_buf, accepts_gz, hdr_buf);
                let _ = device::with_net(|net| net.tcp_close(sock));
                rt.http_sock = None;
                rt.http_rx_len = 0;
            } else if timed_out || closed || rt.http_rx_len >= rx_buf.len() {
                let _ = device::with_net(|net| net.tcp_close(sock));
                rt.http_sock = None;
                rt.http_rx_len = 0;
            }
        }

        // 5. Non-blocking HTTP OTA state machine + MQTT `:1883` bidirectional client
        let (cfg_ready, broker_host, broker_port, do_restart, client_id, boot_id) =
            with_iot_state(|st| {
                let mut host = FixedStr::<16>::new();
                host.set_str(st.config.mqtt_host_str());
                let r = st.restart_mqtt;
                st.restart_mqtt = false;
                (
                    st.config_ready,
                    host,
                    st.config.mqtt_port,
                    r,
                    st.mqtt_client_id,
                    st.boot_id,
                )
            });

        if do_restart {
            match rt.mqtt_phase {
                NbMqttPhase::ConnectingTcp { sock, .. }
                | NbMqttPhase::WaitingConnAck { sock, .. }
                | NbMqttPhase::Connected { sock } => {
                    let disc = encode_disconnect();
                    let _ = device::with_net(|net| {
                        let _ = net.tcp_send(sock, &disc);
                        net.tcp_close(sock)
                    });
                }
                NbMqttPhase::Disconnected => {}
            }
            rt.mqtt_phase = NbMqttPhase::Disconnected;
            with_iot_state(|st| st.mqtt_connected = false);
            rt.last_connect_attempt = now_ms.wrapping_sub(MQTT_RETRY_MS);
        }

        let ota_evt = with_iot_state(|st| {
            let e = st.ota.step(now_ms);
            if !st.ota.is_busy() && st.probe.paused_for_ota {
                st.probe.resume_after_ota(now_ms);
            }
            e
        });

        match &ota_evt {
            OtaStepEvent::Progress {
                command_id,
                status,
                progress,
                message,
            } => {
                if let NbMqttPhase::Connected { sock } = rt.mqtt_phase {
                    let tx = &mut *MQTT_TX_SCRATCH.0.get();
                    let pay = &mut *MQTT_PAYLOAD_SCRATCH.0.get();
                    pay.clear();
                    diagnostics::build_ota_progress_json(
                        pay,
                        command_id.as_str(),
                        status,
                        *progress,
                        message.as_str(),
                    );
                    let _ = mqtt_send_publish(sock, TOPIC_OTA_PROGRESS, pay.as_bytes(), false, tx);
                }
            }
            OtaStepEvent::TriggerReboot {
                ota_offset,
                image_size,
            } => {
                kinfo!(
                    "[OTA] Firmware verified ({} B @ 0x{:06X}), arming eboot & rebooting!",
                    image_size,
                    ota_offset
                );
                let _ = device::with_sys_control(|sys| {
                    sys.apply_ota_and_reboot(*ota_offset, *image_size)
                });
                return;
            }
            OtaStepEvent::None => {}
        }

        if !cfg_ready || broker_host.as_str().is_empty() || !station.connected {
            if !matches!(rt.mqtt_phase, NbMqttPhase::Disconnected) {
                if let NbMqttPhase::ConnectingTcp { sock, .. }
                | NbMqttPhase::WaitingConnAck { sock, .. }
                | NbMqttPhase::Connected { sock } = rt.mqtt_phase
                {
                    let _ = device::with_net(|net| net.tcp_close(sock));
                }
                rt.mqtt_phase = NbMqttPhase::Disconnected;
                with_iot_state(|st| st.mqtt_connected = false);
            }
            return;
        }

        match rt.mqtt_phase {
            NbMqttPhase::Disconnected => {
                if now_ms.wrapping_sub(rt.last_connect_attempt) < MQTT_RETRY_MS {
                    return;
                }
                rt.last_connect_attempt = now_ms;
                if let Ok(sock) =
                    device::with_net(|net| net.tcp_connect(broker_host.as_str(), broker_port))
                {
                    rt.mqtt_phase = NbMqttPhase::ConnectingTcp {
                        sock,
                        since_ms: now_ms,
                    };
                }
            }
            NbMqttPhase::ConnectingTcp { sock, since_ms } => {
                let connected =
                    device::with_net(|net| Ok(net.tcp_is_connected(sock))).unwrap_or(false);
                if connected {
                    let tx = &mut *MQTT_TX_SCRATCH.0.get();
                    let accum = &mut *MQTT_RX_ACCUM.0.get();
                    accum.clear();
                    let mut will_pay = FixedStr::<96>::new();
                    let _ = write!(
                        will_pay,
                        "{{\"deviceId\":\"{}\",\"online\":false}}",
                        DEVICE_ID
                    );
                    let will = MqttWill {
                        topic: TOPIC_STATUS,
                        payload: will_pay.as_bytes(),
                        qos: 1,
                        retain: true,
                    };
                    if let Some(conn_len) = encode_connect(client_id.as_str(), 20, Some(will), tx) {
                        if device::with_net(|net| net.tcp_send(sock, &tx[..conn_len])).is_ok() {
                            rt.mqtt_phase = NbMqttPhase::WaitingConnAck {
                                sock,
                                since_ms: now_ms,
                            };
                            return;
                        }
                    }
                    let _ = device::with_net(|net| net.tcp_close(sock));
                    rt.mqtt_phase = NbMqttPhase::Disconnected;
                } else if now_ms.wrapping_sub(since_ms) >= 2_500 {
                    let _ = device::with_net(|net| net.tcp_close(sock));
                    rt.mqtt_phase = NbMqttPhase::Disconnected;
                }
            }
            NbMqttPhase::WaitingConnAck { sock, since_ms } => {
                if !device::with_net(|net| Ok(net.tcp_is_connected(sock))).unwrap_or(false) {
                    let _ = device::with_net(|net| net.tcp_close(sock));
                    rt.mqtt_phase = NbMqttPhase::Disconnected;
                    return;
                }
                let accum = &mut *MQTT_RX_ACCUM.0.get();
                let frame_buf = &mut *MQTT_FRAME_SCRATCH.0.get();
                let mut chunk = [0u8; 96];
                let n = device::with_net(|net| net.tcp_recv(sock, &mut chunk)).unwrap_or(0);
                if n > 0 {
                    accum.push(&chunk[..n]);
                    if let Ok(Some(frame)) = accum.next_frame(frame_buf) {
                        if let Ok(InboundMqttPacket::ConnAck { return_code: 0 }) =
                            parse_packet(frame)
                        {
                            let tx = &mut *MQTT_TX_SCRATCH.0.get();
                            if let Some(sub_len) = encode_subscribe(1, TOPIC_COMMANDS, 0, tx) {
                                let _ = device::with_net(|net| net.tcp_send(sock, &tx[..sub_len]));
                            }
                            let (led_name, visits) = with_iot_state(|st| {
                                st.mqtt_connected = true;
                                st.pending_visit_publish = false;
                                st.pending_status_publish = false;
                                (st.led.state_name(), st.page_visits)
                            });
                            let pay = &mut *MQTT_PAYLOAD_SCRATCH.0.get();
                            pay.clear();
                            diagnostics::build_device_status_json(
                                pay,
                                true,
                                boot_id.as_str(),
                                led_name,
                                station.rssi,
                            );
                            let _ =
                                mqtt_send_publish(sock, TOPIC_STATUS, pay.as_bytes(), true, tx);

                            pay.clear();
                            diagnostics::build_diagnostics_json(
                                pay,
                                boot_id.as_str(),
                                led_name,
                                station.rssi,
                            );
                            let _ = mqtt_send_publish(
                                sock,
                                TOPIC_DIAGNOSTICS,
                                pay.as_bytes(),
                                false,
                                tx,
                            );

                            pay.clear();
                            diagnostics::build_visit_json(pay, boot_id.as_str(), visits, "/sync");
                            let _ =
                                mqtt_send_publish(sock, TOPIC_VISITS, pay.as_bytes(), false, tx);

                            pay.clear();
                            diagnostics::build_event_json(
                                pay,
                                "INFO",
                                "MQTT",
                                "Connected to broker",
                            );
                            let _ =
                                mqtt_send_publish(sock, TOPIC_EVENTS, pay.as_bytes(), false, tx);

                            kinfo!(
                                "[MQTT] Connected to {}:{} & subscribed {}",
                                broker_host.as_str(),
                                broker_port,
                                TOPIC_COMMANDS
                            );
                            rt.mqtt_phase = NbMqttPhase::Connected { sock };
                            rt.last_sync_ms = now_ms;
                            rt.last_ping_ms = now_ms;
                            return;
                        }
                        let _ = device::with_net(|net| net.tcp_close(sock));
                        rt.mqtt_phase = NbMqttPhase::Disconnected;
                        return;
                    }
                }
                if now_ms.wrapping_sub(since_ms) >= 2_500 {
                    let _ = device::with_net(|net| net.tcp_close(sock));
                    rt.mqtt_phase = NbMqttPhase::Disconnected;
                }
            }
            NbMqttPhase::Connected { sock } => {
                if !device::with_net(|net| Ok(net.tcp_is_connected(sock))).unwrap_or(false) {
                    let _ = device::with_net(|net| net.tcp_close(sock));
                    rt.mqtt_phase = NbMqttPhase::Disconnected;
                    with_iot_state(|st| st.mqtt_connected = false);
                    kwarn!("[MQTT] Disconnected from broker, will auto-retry...");
                    return;
                }

                pump_mqtt_inbound(sock, boot_id.as_str(), station.rssi);

                let tx = &mut *MQTT_TX_SCRATCH.0.get();
                let pay = &mut *MQTT_PAYLOAD_SCRATCH.0.get();
                let (do_visit, do_status, visits, led_name, do_scan, ota_busy) =
                    with_iot_state(|st| {
                        let v = st.pending_visit_publish;
                        st.pending_visit_publish = false;
                        let s = st.pending_status_publish;
                        st.pending_status_publish = false;
                        let scan = st.probe.should_run_now(station.connected, now_ms);
                        (
                            v,
                            s,
                            st.page_visits,
                            st.led.state_name(),
                            scan,
                            st.ota.is_busy(),
                        )
                    });

                if do_visit {
                    pay.clear();
                    diagnostics::build_visit_json(pay, boot_id.as_str(), visits, "/");
                    if mqtt_send_publish(sock, TOPIC_VISITS, pay.as_bytes(), false, tx) {
                        rt.last_sync_ms = now_ms;
                    }
                }
                if do_status {
                    pay.clear();
                    diagnostics::build_device_status_json(
                        pay,
                        true,
                        boot_id.as_str(),
                        led_name,
                        station.rssi,
                    );
                    let _ = mqtt_send_publish(sock, TOPIC_STATUS, pay.as_bytes(), true, tx);
                }
                if do_scan {
                    pay.clear();
                    if let Ok(found) = execute_scan_into_json(pay) {
                        with_iot_state(|st| st.probe.last_ap_count = found as i32);
                        let _ =
                            mqtt_send_publish(sock, TOPIC_WIFI_SCAN, pay.as_bytes(), false, tx);
                    }
                }
                if !ota_busy
                    && (now_ms.wrapping_sub(rt.last_sync_ms) as i32) >= (MQTT_SYNC_MS as i32)
                {
                    rt.last_sync_ms = now_ms;
                    pay.clear();
                    diagnostics::build_visit_json(pay, boot_id.as_str(), visits, "/sync");
                    let _ = mqtt_send_publish(sock, TOPIC_VISITS, pay.as_bytes(), false, tx);

                    pay.clear();
                    diagnostics::build_diagnostics_json(
                        pay,
                        boot_id.as_str(),
                        led_name,
                        station.rssi,
                    );
                    let _ =
                        mqtt_send_publish(sock, TOPIC_DIAGNOSTICS, pay.as_bytes(), false, tx);
                }
                if (now_ms.wrapping_sub(rt.last_ping_ms) as i32) >= 12_000 {
                    rt.last_ping_ms = now_ms;
                    let ping = encode_pingreq();
                    let _ = device::with_net(|net| net.tcp_send(sock, &ping));
                }
            }
        }
    }
}
