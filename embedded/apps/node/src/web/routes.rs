//! Product-specific HTTP routes and authentication.

use super::ui_assets::{FlashAsset, UI_DASHBOARD_BODY_GZ, UI_LOGIN_BODY_GZ, UI_PASSWORD_BODY_GZ};
use crate::{
    config::{
        self, try_random_salt_16, DeviceConfig, ADMIN_USER, BUILD_TIME, DEFAULT_PASSWORD,
        DEVICE_ID, FIRMWARE_TAG, FIRMWARE_VERSION, LOGIN_LOCK_MS,
    },
    diagnostics, wake_network, with_iot_state, IotState,
};
use core::fmt::Write;
#[cfg(any(feature = "mqtt", feature = "ota"))]
use gienah_hal::parse_ipv4;
use gienah_os_core::{device, kinfo};
use gienah_service::{
    crypto,
    http::{extract_form_field, HttpMethod, ParsedHttpHeaders, ParsedHttpRequest},
    http_server::BodyBuffer,
    json::write_json_escaped,
};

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

/// Already-computed authentication digests from the same buffered request.
/// The route rechecks the salt, current password and session when committing.
pub(super) struct AuthProof {
    salt: [u8; 16],
    digest: [u8; 32],
    replacement: Option<([u8; 16], [u8; 32])>,
}

fn verify_password(config: &DeviceConfig, password: &str, proof: Option<&AuthProof>) -> bool {
    match proof {
        Some(proof) => {
            proof.salt == config.salt
                && crypto::constant_time_eq_32(&proof.digest, &config.password_digest)
        }
        None => config.verify_password(password),
    }
}

/// Pure-Rust HTTP route processor for the RTOS and synchronous callers.
#[inline(never)]
pub fn handle_http_request(
    req: &ParsedHttpRequest<'_>,
    now_ms: u32,
    body_out: &mut BodyBuffer,
) -> HttpAction {
    handle_http_request_with_proof(req, now_ms, body_out, None)
}

#[inline(never)]
pub(super) fn handle_http_request_with_proof(
    req: &ParsedHttpRequest<'_>,
    now_ms: u32,
    body_out: &mut BodyBuffer,
    proof: Option<&AuthProof>,
) -> HttpAction {
    body_out.clear();
    let station = device::with_net(|net| Ok(net.station_status()))
        .unwrap_or_else(|_| gienah_hal::WifiStationStatus::disconnected());

    let mut wake_network_requested = false;
    let action = with_iot_state(|st| match (req.method, req.path) {
        (HttpMethod::Get, "/favicon.ico") => HttpAction::Empty204,
        #[cfg(feature = "panel-link")]
        (HttpMethod::Get, "/api/panel" | "/api/link" | "/api/link/events" | "/api/vision")
        | (HttpMethod::Post, "/api/panel/brightness" | "/api/vision/command") => {
            panel_request(st, req, now_ms, body_out)
        }
        #[cfg(feature = "panel-link")]
        (HttpMethod::Get, path)
            if path.starts_with("/api/link/events/")
                || path.starts_with("/api/panel/commands/") =>
        {
            panel_request(st, req, now_ms, body_out)
        }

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
                plain_title: "Gienah Node Login",
                csrf_cookie: None,
            }
        }

        (HttpMethod::Get, "/change-password") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return HttpAction::Redirect { location: "/login" };
            }
            HttpAction::HtmlPage {
                body_asset: &UI_PASSWORD_BODY_GZ,
                plain_title: "Gienah Node · Change Admin Password",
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
            #[cfg(feature = "mqtt")]
            {
                st.pending_visit_publish = true;
                wake_network_requested = true;
            }
            HttpAction::HtmlPage {
                body_asset: &UI_DASHBOARD_BODY_GZ,
                plain_title: "Gienah Node Console",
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
                 \"mqttEnabled\":{},\"mqttConnected\":{},\"mqttHost\":\"{}\",\"mqttPort\":{},\
                 \"networkType\":\"{}\",\"runtimeMode\":\"{}\",\"cpuFreqMHz\":{},\"heapTotal\":{},\
                 \"freeHeap\":{},\"maxFreeBlockSize\":{},\"heapFragmentation\":{},\
                 \"firmwareVersion\":\"{}\",\"firmwareTag\":\"{}\",\"buildTime\":\"{}\",\
                 \"sketchSize\":{},\"freeSketchSpace\":{},\"resetReason\":\"{}\",\"ledState\":\"{}\",\
                 \"otaEnabled\":{},\"otaStatus\":\"{}\",\"otaProgress\":{},\"otaMessage\":\"",
                DEVICE_ID,
                st.boot_id.as_str(),
                st.page_visits,
                now_ms,
                station.ip[0],
                station.ip[1],
                station.ip[2],
                station.ip[3],
                if station.connected { "true" } else { "false" },
                diagnostics::JsonRssi(station.rssi),
                cfg!(feature = "mqtt"),
                cfg!(feature = "mqtt") && st.mqtt_connected,
                st.config.mqtt_host_str(),
                st.config.mqtt_port,
                if m.runtime_mode == "rtos/qemu" { "qemu-ethernet" } else { "wifi" },
                m.runtime_mode,
                m.cpu_mhz,
                m.heap_capacity,
                m.free_heap,
                m.max_free_block,
                m.heap_frag,
                FIRMWARE_VERSION,
                FIRMWARE_TAG,
                BUILD_TIME,
                m.sketch_size,
                m.free_ota_space,
                m.reset_reason,
                st.led.state_name(),
                cfg!(feature = "ota"),
                st.ota_status(),
                st.ota_progress(),
            );
            write_json_escaped(body_out, st.ota_message());
            let _ = write!(
                body_out,
                "\",\"wifiProbeEnabled\":{},\"wifiProbeInterval\":{},\"wifiScanCount\":{},\"wifiScanning\":{}}}",
                if st.probe.periodic_enabled { "true" } else { "false" },
                st.probe.interval_sec(),
                st.probe.last_ap_count,
                if st.probe.scanning_requested || st.probe.scan_in_progress() { "true" } else { "false" }
            );
            if !body_out.as_str().ends_with('}') {
                return json_err_into(body_out, 500, "设备状态超出响应容量");
            }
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
                && verify_password(&st.config, pass, proof);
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
            if st.begin_session(now_ms).is_err() {
                st.session_active = false;
                return json_err_into(body_out, 503, "设备随机数源不可用");
            }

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

            if new_p.len() < 8 || new_p.len() > 64 || new_p == DEFAULT_PASSWORD {
                return json_err_into(
                    body_out,
                    400,
                    "新密码至少 8 位且不能使用默认密码（最多 64 字节）",
                );
            }
            if new_p != cfm_p || new_p == old_p {
                return json_err_into(body_out, 400, "两次新密码不一致，或新旧密码相同");
            }

            if old_p.is_empty() || old_p.len() > 64 || !verify_password(&st.config, old_p, proof) {
                return json_err_into(body_out, 400, "当前密码错误");
            }

            let mut next = st.config;
            if let Some(proof) = proof {
                let Some((salt, digest)) = proof.replacement else {
                    return json_err_into(body_out, 503, "设备随机数源不可用");
                };
                next.salt = salt;
                next.password_digest = digest;
                next.password_changed = 1;
            } else {
                let Ok(new_salt) = try_random_salt_16() else {
                    return json_err_into(body_out, 503, "设备随机数源不可用");
                };
                next.set_new_password(new_p, new_salt);
            }
            old_b.fill(0);
            new_b.fill(0);
            cfm_b.fill(0);

            if st.replace_config(next).is_err() {
                return json_err_into(body_out, 500, "保存失败，请检查 Flash 存储");
            }
            #[cfg(feature = "mqtt")]
            if !st.config.mqtt_host_str().is_empty() {
                st.restart_mqtt = true;
                wake_network_requested = true;
            }
            kinfo!("[Auth] Admin password updated & persisted to Flash");
            json_ok_into(body_out)
        }

        (HttpMethod::Post, "/api/wifi") => save_wifi(st, req, now_ms, body_out),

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
            #[cfg(not(feature = "mqtt"))]
            {
                json_err_into(body_out, 409, "当前固件未启用 MQTT")
            }
            #[cfg(feature = "mqtt")]
            {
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

                let mut next = st.config;
                next.set_mqtt_host(host);
                next.mqtt_port = port_u32 as u16;
                if st.replace_config(next).is_err() {
                    return json_err_into(body_out, 500, "保存失败，请检查 Flash 存储");
                }
                st.restart_mqtt = true;
                wake_network_requested = true;
                kinfo!("[MQTT] Broker saved: {}:{}", host, port_u32);
                json_ok_into(body_out)
            }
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
            #[cfg(feature = "mqtt")]
            {
                st.pending_status_publish = true;
                wake_network_requested = true;
            }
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
            wake_network_requested = true;
            json_ok_into(body_out)
        }

        (HttpMethod::Post, "/api/ota") => {
            if !st.has_valid_session(req.cookie, now_ms) {
                return json_err_into(body_out, 401, "请先登录");
            }
            if st.config.password_changed == 0 {
                return json_err_into(body_out, 403, "请先修改默认密码");
            }
            if !st.has_valid_csrf(req.cookie, req.csrf_token, now_ms) {
                return json_err_into(body_out, 403, "安全校验失败，请刷新页面");
            }
            #[cfg(not(feature = "ota"))]
            {
                json_err_into(body_out, 409, "当前固件未启用 OTA")
            }
            #[cfg(feature = "ota")]
            {
                if !station.connected {
                    return json_err_into(
                        body_out,
                        409,
                        "设备尚未连接上游 Wi-Fi，请改用本地文件直传",
                    );
                }
                if st.changing_network() || st.ota_busy() {
                    return json_err_into(body_out, 409, "正在切换网络或执行升级，请稍后再试");
                }
                let mut url_buf = [0u8; 220];
                let mut ver_buf = [0u8; 24];
                let mut sz_buf = [0u8; 16];
                let url = extract_form_field(req.body, "url", &mut url_buf)
                    .unwrap_or("")
                    .trim();
                let ver = extract_form_field(req.body, "version", &mut ver_buf)
                    .unwrap_or("")
                    .trim();
                let size_s = extract_form_field(req.body, "size", &mut sz_buf)
                    .unwrap_or("")
                    .trim();
                let size = if size_s.is_empty() {
                    0u32
                } else {
                    let Ok(parsed) = size_s.parse::<u32>() else {
                        return json_err_into(body_out, 400, "固件字节大小无效");
                    };
                    parsed
                };
                let Some((host, _port, _path)) = gienah_service::ota::parse_http_url(url) else {
                    return json_err_into(
                        body_out,
                        400,
                        "请输入有效的 HTTP 地址（例如 http://192.168.9.32:8080/ota/update.bin）",
                    );
                };
                let Some(ip) = parse_ipv4(host) else {
                    return json_err_into(
                        body_out,
                        400,
                        "固件 URL 主机必须是 IPv4 地址（暂不支持域名或 HTTPS）",
                    );
                };
                if ip[0] == 0 || ip[0] == 127 || ip[0] >= 224 {
                    return json_err_into(body_out, 400, "固件服务器 IPv4 地址无效");
                }
                if !st.ota.schedule("web-url", ver, url, size) {
                    return json_err_into(body_out, 409, "升级任务创建失败或正在执行");
                }
                st.probe.pause_for_ota();
                wake_network_requested = true;
                kinfo!("[OTA] Scheduled HTTP pull from Web Console: {}", url);
                json_ok_into(body_out)
            }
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

    if wake_network_requested {
        wake_network();
    }
    action
}

/// Persist before acknowledging. A separate, post-response step is
/// responsible for switching interfaces. Never return the password in JSON.
#[inline(never)]
fn save_wifi(
    st: &mut IotState,
    req: &ParsedHttpRequest<'_>,
    now: u32,
    out: &mut BodyBuffer,
) -> HttpAction {
    if !st.has_valid_session(req.cookie, now) {
        return json_err_into(out, 401, "请先登录");
    }
    if st.config.password_changed == 0 {
        return json_err_into(out, 403, "请先修改默认密码");
    }
    if !st.has_valid_csrf(req.cookie, req.csrf_token, now) {
        return json_err_into(out, 403, "安全校验失败，请刷新页面");
    }
    if st.changing_network() || st.ota_busy() {
        return json_err_into(out, 409, "正在切换网络或更新固件，请稍后再试");
    }
    // An explicitly empty password selects an open AP. A missing, malformed
    // or repeated field must never silently select an open network.
    let mut fields = req
        .body
        .split('&')
        .map(|pair| pair.split_once('=').map(|(key, _)| key));
    if !matches!(
        (fields.next(), fields.next(), fields.next()),
        (Some(Some("ssid")), Some(Some("password")), None)
            | (Some(Some("password")), Some(Some("ssid")), None)
    ) {
        return json_err_into(out, 400, "配网表单无效");
    }
    let mut name = [0u8; 32];
    let mut secret = [0u8; 64];
    let Some(ssid) = extract_form_field(req.body, "ssid", &mut name) else {
        return json_err_into(out, 400, "网络名称无效");
    };
    let Some(pass) = extract_form_field(req.body, "password", &mut secret) else {
        return json_err_into(out, 400, "网络密码无效");
    };
    if !config::valid_wifi_credentials(ssid, pass) {
        secret.fill(0);
        return json_err_into(out, 400, "请检查网络名称、密码长度及设备支持的字符");
    }
    let mut next = st.config;
    next.set_wifi_credentials(ssid, pass);
    secret.fill(0);
    if st.replace_config(next).is_err() {
        return json_err_into(out, 500, "保存失败，网络配置未切换");
    }
    st.defer_wifi_join();
    json_ok_into(out)
}

#[cfg(feature = "panel-link")]
fn panel_request(
    st: &mut IotState,
    req: &ParsedHttpRequest<'_>,
    now: u32,
    out: &mut BodyBuffer,
) -> HttpAction {
    if !st.has_valid_session(req.cookie, now) {
        return json_err_into(out, 401, "请先登录");
    }
    if st.config.password_changed == 0 {
        return json_err_into(out, 403, "请先修改默认密码");
    }
    let result = if req.method == HttpMethod::Post {
        if !st.has_valid_csrf(req.cookie, req.csrf_token, now) {
            return json_err_into(out, 403, "安全校验失败，请刷新页面");
        }
        if st.changing_network() || st.ota_busy() {
            return json_err_into(out, 409, "网关忙，请稍后重试");
        }
        crate::panel::web::submit(now, req.path, req.body, out)
    } else {
        crate::panel::web::get(now, req.path, out)
    };
    match result {
        Ok(status) => HttpAction::Json {
            status,
            set_session_cookies: None,
            clear_cookies: false,
        },
        Err(400) => json_err_into(out, 400, "参数无效"),
        Err(404) => json_err_into(out, 404, "记录不存在或已过期"),
        Err(409) => json_err_into(out, 409, "面板会话已变化或网关忙，请刷新后重新确认"),
        Err(503) => json_err_into(out, 503, "面板未连接或通信不可用"),
        Err(_) => json_err_into(out, 500, "设备状态超出响应容量"),
    }
}

fn json_ok_into(body_out: &mut BodyBuffer) -> HttpAction {
    body_out.set_str("{\"ok\":true}");
    HttpAction::Json {
        status: 200,
        set_session_cookies: None,
        clear_cookies: false,
    }
}

fn json_err_into(body_out: &mut BodyBuffer, status: u16, msg: &str) -> HttpAction {
    body_out.clear();
    let _ = write!(body_out, "{{\"error\":\"");
    write_json_escaped(body_out, msg);
    let _ = write!(body_out, "\"}}");
    HttpAction::Json {
        status,
        set_session_cookies: None,
        clear_cookies: false,
    }
}

/// Inspect headers for `POST /api/ota/upload`. Returns `None` for all other routes.
#[inline(never)]
pub(super) fn handle_ota_upload_begin(
    headers: &ParsedHttpHeaders<'_>,
    initial_body: &[u8],
    now_ms: u32,
    body_out: &mut BodyBuffer,
) -> Option<Result<(), HttpAction>> {
    if !matches!(
        (headers.method, headers.path),
        (HttpMethod::Post, "/api/ota/upload")
    ) {
        return None;
    }
    body_out.clear();
    let res = with_iot_state(|st| {
        if !st.has_valid_session(headers.cookie, now_ms) {
            return Err(json_err_into(body_out, 401, "请先登录"));
        }
        if st.config.password_changed == 0 {
            return Err(json_err_into(body_out, 403, "请先修改默认密码"));
        }
        if !st.has_valid_csrf(headers.cookie, headers.csrf_token, now_ms) {
            return Err(json_err_into(body_out, 403, "安全校验失败，请刷新页面"));
        }
        #[cfg(not(feature = "ota"))]
        {
            let _ = initial_body;
            Err(json_err_into(body_out, 409, "当前固件未启用 OTA"))
        }
        #[cfg(feature = "ota")]
        {
            if st.changing_network() || st.ota_busy() {
                return Err(json_err_into(
                    body_out,
                    409,
                    "正在切换网络或执行升级，请稍后再试",
                ));
            }
            let Ok(total_size) = u32::try_from(headers.content_length) else {
                return Err(json_err_into(body_out, 400, "固件文件大小超出限制"));
            };
            if total_size == 0 {
                return Err(json_err_into(body_out, 400, "请选择非空的 .bin 固件文件"));
            }
            match st.ota.begin_upload(
                "web-upload",
                "web-upload",
                total_size,
                headers.md5_hex,
                now_ms,
            ) {
                Ok(ev) => {
                    st.probe.pause_for_ota();
                    #[cfg(feature = "mqtt")]
                    {
                        st.pending_ota_event = Some(ev);
                    }
                    #[cfg(not(feature = "mqtt"))]
                    let _ = ev;
                }
                Err(msg) => return Err(json_err_into(body_out, 400, msg)),
            }
            if !initial_body.is_empty() {
                match st.ota.write_upload_chunk(initial_body, now_ms) {
                    Ok(ev) => {
                        #[cfg(feature = "mqtt")]
                        if !matches!(ev, gienah_service::ota::OtaStepEvent::None) {
                            st.pending_ota_event = Some(ev);
                        }
                        #[cfg(not(feature = "mqtt"))]
                        let _ = ev;
                    }
                    Err(msg) => {
                        st.probe.resume_after_ota(now_ms);
                        return Err(json_err_into(body_out, 400, msg));
                    }
                }
            }
            kinfo!(
                "[OTA] Receiving direct Web upload ({} bytes)",
                headers.content_length
            );
            Ok(())
        }
    });
    if res.is_ok() {
        wake_network();
    }
    Some(res)
}

#[inline(never)]
pub(super) fn handle_ota_upload_chunk(
    chunk: &[u8],
    now_ms: u32,
    body_out: &mut BodyBuffer,
) -> Option<HttpAction> {
    #[cfg(not(feature = "ota"))]
    {
        let _ = (chunk, now_ms);
        Some(json_err_into(body_out, 409, "当前固件未启用 OTA"))
    }
    #[cfg(feature = "ota")]
    {
        let mut wake = false;
        let out = with_iot_state(|st| match st.ota.write_upload_chunk(chunk, now_ms) {
            Ok(ev) => {
                #[cfg(feature = "mqtt")]
                if !matches!(ev, gienah_service::ota::OtaStepEvent::None) {
                    st.pending_ota_event = Some(ev);
                    wake = true;
                }
                #[cfg(not(feature = "mqtt"))]
                let _ = ev;
                None
            }
            Err(msg) => {
                st.probe.resume_after_ota(now_ms);
                Some(json_err_into(body_out, 400, msg))
            }
        });
        if wake {
            wake_network();
        }
        out
    }
}

#[inline(never)]
pub(super) fn handle_ota_upload_finish(now_ms: u32, body_out: &mut BodyBuffer) -> HttpAction {
    body_out.clear();
    #[cfg(not(feature = "ota"))]
    {
        let _ = now_ms;
        json_err_into(body_out, 409, "当前固件未启用 OTA")
    }
    #[cfg(feature = "ota")]
    {
        let action = with_iot_state(|st| match st.ota.finish_upload(now_ms) {
            Ok(ev) => {
                #[cfg(feature = "mqtt")]
                {
                    st.pending_ota_event = Some(ev);
                }
                #[cfg(not(feature = "mqtt"))]
                let _ = ev;
                kinfo!("[OTA] Direct Web upload verified; scheduling reboot handoff");
                body_out.set_str("{\"ok\":true,\"rebooting\":true}");
                HttpAction::Json {
                    status: 200,
                    set_session_cookies: None,
                    clear_cookies: false,
                }
            }
            Err(msg) => {
                st.probe.resume_after_ota(now_ms);
                json_err_into(body_out, 400, msg)
            }
        });
        wake_network();
        action
    }
}

pub(super) fn handle_ota_upload_abort() {
    #[cfg(feature = "ota")]
    {
        let now = gienah_kernel::tick_count();
        with_iot_state(|st| {
            let ev = st.ota.cancel_upload("Upload connection closed prematurely");
            if !st.ota.is_busy() && st.probe.paused_for_ota {
                st.probe.resume_after_ota(now);
            }
            #[cfg(feature = "mqtt")]
            if !matches!(ev, gienah_service::ota::OtaStepEvent::None) {
                st.pending_ota_event = Some(ev);
            }
            #[cfg(not(feature = "mqtt"))]
            let _ = ev;
        });
        wake_network();
    }
}

/// A password request held by the SDK's single HTTP client. The transport
/// retains immutable request bytes until both KDF stages finish.
#[cfg(feature = "sdk-hosted")]
pub(super) struct PendingAuth {
    kdf: crypto::PasswordKdf,
    salt: [u8; 16],
    change: bool,
    replacement: Option<([u8; 32], [u8; 16])>,
}

#[cfg(feature = "sdk-hosted")]
impl PendingAuth {
    #[inline(never)]
    pub(super) fn prepare(req: &ParsedHttpRequest<'_>, now_ms: u32) -> Option<Self> {
        let change = match (req.method, req.path) {
            (HttpMethod::Post, "/api/login") => false,
            (HttpMethod::Post, "/api/password") => true,
            _ => return None,
        };
        let maybe_salt = with_iot_state(|st| {
            if !st.config_ready {
                return None;
            }
            if change {
                if !st.has_valid_csrf(req.cookie, req.csrf_token, now_ms) {
                    return None;
                }
            } else if st
                .login_locked_until_ms
                .is_some_and(|until| (until.wrapping_sub(now_ms) as i32) > 0)
            {
                return None;
            }
            Some(st.config.salt)
        });
        let salt = maybe_salt?;
        let mut password_buf = [0u8; 72];
        let pass = if change {
            extract_form_field(req.body, "old", &mut password_buf)?
        } else {
            let mut user_buf = [0u8; 32];
            if extract_form_field(req.body, "username", &mut user_buf)? != ADMIN_USER {
                return None;
            }
            extract_form_field(req.body, "password", &mut password_buf)?
        };
        if pass.is_empty() || pass.len() > 64 {
            return None;
        }
        if change {
            let mut new_buf = [0; 72];
            let mut confirm_buf = [0; 72];
            let new_pass = extract_form_field(req.body, "newpass", &mut new_buf)?;
            let confirm = extract_form_field(req.body, "confirm", &mut confirm_buf)?;
            let valid = (8..=64).contains(&new_pass.len())
                && new_pass != DEFAULT_PASSWORD
                && new_pass == confirm
                && new_pass != pass;
            new_buf.fill(0);
            confirm_buf.fill(0);
            if !valid {
                password_buf.fill(0);
                return None;
            }
        }
        let kdf = crypto::PasswordKdf::new(pass.as_bytes(), &salt);
        password_buf.fill(0);
        Some(Self {
            kdf,
            salt,
            change,
            replacement: None,
        })
    }

    #[inline(never)]
    pub(super) fn advance(
        &mut self,
        req: &ParsedHttpRequest<'_>,
        now_ms: u32,
    ) -> Option<AuthProof> {
        const ROUNDS_PER_POLL: u16 = 256;
        let digest = self.kdf.advance(ROUNDS_PER_POLL)?;
        if let Some((old, new_salt)) = self.replacement {
            return Some(AuthProof {
                salt: self.salt,
                digest: old,
                replacement: Some((new_salt, digest)),
            });
        }
        let proof = AuthProof {
            salt: self.salt,
            digest,
            replacement: None,
        };
        let valid_old = self.change
            && with_iot_state(|st| {
                st.config_ready
                    && st.has_valid_csrf(req.cookie, req.csrf_token, now_ms)
                    && st.config.salt == self.salt
                    && crypto::constant_time_eq_32(&st.config.password_digest, &digest)
            });
        if valid_old {
            let mut new_buf = [0; 72];
            if let (Some(password), Ok(new_salt)) = (
                extract_form_field(req.body, "newpass", &mut new_buf),
                try_random_salt_16(),
            ) {
                self.kdf = crypto::PasswordKdf::new(password.as_bytes(), &new_salt);
                self.replacement = Some((digest, new_salt));
                new_buf.fill(0);
                return None;
            }
            new_buf.fill(0);
        }
        Some(proof)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "ESPSESSID=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const CSRF: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn request<'a>(
        method: HttpMethod,
        path: &'a str,
        cookie: &'a str,
        csrf_token: &'a str,
        body: &'a str,
    ) -> ParsedHttpRequest<'a> {
        ParsedHttpRequest {
            method,
            path,
            cookie,
            csrf_token,
            accepts_gzip: true,
            content_length: body.len(),
            body,
        }
    }

    #[test]
    fn web_profile_reports_service_availability_and_preserves_disabled_configuration() {
        let _guard = crate::reset_test_state();
        let stored = with_iot_state(|state| {
            let mut config = DeviceConfig::empty();
            config.seq = 17;
            config.set_mqtt_host("192.168.5.10");
            config.mqtt_port = 1884;
            config.password_changed = 1;
            let record = config.to_record_bytes();
            // Start with an existing Flash record from a prior firmware.
            state.config = DeviceConfig::from_record_bytes(&record, true).unwrap();
            state.config_ready = true;
            state.session_active = true;
            state.session_token = [b'a'; 32];
            state.csrf_token = [b'b'; 32];
            state.session_since_ms = 10;
            state.restart_mqtt = false;
            state.pending_visit_publish = false;
            state.mqtt_connected = true;
            // Exercise a long, valid status response near the fixed buffer limit.
            state.boot_id.set_str("test-boot-fffffffffffff");
            state.page_visits = u32::MAX;
            record
        });
        let mut body = BodyBuffer::new();
        let change = "host=192.168.5.20&port=1883";
        let unauthorized = request(HttpMethod::Post, "/api/mqtt", "", "", change);
        assert!(matches!(
            handle_http_request(&unauthorized, 11, &mut body),
            HttpAction::Json { status: 401, .. }
        ));
        let wrong_csrf = request(HttpMethod::Post, "/api/mqtt", SESSION, "", change);
        assert!(matches!(
            handle_http_request(&wrong_csrf, 11, &mut body),
            HttpAction::Json { status: 403, .. }
        ));
        let wifi = "ssid=Lab+Network&password=secret42";
        for (cookie, token, data, status) in [
            ("", "", wifi, 401),
            (SESSION, "wrong", wifi, 403),
            (SESSION, CSRF, "ssid=Lab", 400),
            (SESSION, CSRF, "ssid=Lab&password", 400),
            (SESSION, CSRF, "ssid=Lab&password=%", 400),
            (SESSION, CSRF, "ssid=Lab&password=1234567", 400),
            (SESSION, CSRF, "ssid=Lab%0D%0A&password=", 400),
            (SESSION, CSRF, "ssid=Lab&password=&password=secret42", 400),
            (SESSION, CSRF, wifi, 500), // No registered Flash. Keep both config and link.
            (SESSION, CSRF, "password=&ssid=Open", 500),
        ] {
            let r = request(HttpMethod::Post, "/api/wifi", cookie, token, data);
            assert!(matches!(handle_http_request(&r, 11, &mut body),
                HttpAction::Json { status: actual, .. } if actual == status));
            assert!(!body.as_str().contains("secret42"));
            assert!(!with_iot_state(|st| st.changing_network()));
        }
        with_iot_state(|state| state.config.password_changed = 0);
        let authorized = request(HttpMethod::Post, "/api/mqtt", SESSION, CSRF, change);
        assert!(matches!(
            handle_http_request(&authorized, 11, &mut body),
            HttpAction::Json { status: 403, .. }
        ));
        with_iot_state(|state| state.config.password_changed = 1);

        #[cfg(not(feature = "mqtt"))]
        {
            assert!(matches!(
                handle_http_request(&authorized, 11, &mut body),
                HttpAction::Json { status: 409, .. }
            ));
            assert!(body.as_str().contains("未启用 MQTT"));
        }
        #[cfg(feature = "mqtt")]
        {
            // Full firmware retains its original route-level input validation.
            let invalid = request(
                HttpMethod::Post,
                "/api/mqtt",
                SESSION,
                CSRF,
                "host=127.0.0.1&port=1883",
            );
            assert!(matches!(
                handle_http_request(&invalid, 11, &mut body),
                HttpAction::Json { status: 400, .. }
            ));
        }

        with_iot_state(|state| {
            assert_eq!(state.config.to_record_bytes(), stored);
            assert!(state.config.active_sector_b);
            assert!(!state.restart_mqtt);
        });

        let status = request(HttpMethod::Get, "/api/status", SESSION, "", "");
        assert!(matches!(
            handle_http_request(&status, 11, &mut body),
            HttpAction::Json { status: 200, .. }
        ));
        assert!(body.as_str().ends_with('}'));
        assert!(body.as_str().contains(if cfg!(feature = "mqtt") {
            "\"mqttEnabled\":true,\"mqttConnected\":true"
        } else {
            "\"mqttEnabled\":false,\"mqttConnected\":false"
        }));
        assert!(body.as_str().contains(if cfg!(feature = "ota") {
            "\"otaEnabled\":true"
        } else {
            "\"otaEnabled\":false,\"otaStatus\":\"DISABLED\""
        }));

        let ota_unauth = request(
            HttpMethod::Post,
            "/api/ota",
            "",
            "",
            "url=http%3A%2F%2F192.168.1.9%2Ffw.bin",
        );
        assert!(matches!(
            handle_http_request(&ota_unauth, 11, &mut body),
            HttpAction::Json { status: 401, .. }
        ));
        let upload_hdr = ParsedHttpHeaders {
            method: HttpMethod::Post,
            path: "/api/ota/upload",
            cookie: SESSION,
            csrf_token: "wrong",
            accepts_gzip: false,
            content_length: 4096,
            md5_hex: None,
        };
        assert!(matches!(
            handle_ota_upload_begin(&upload_hdr, &[], 11, &mut body),
            Some(Err(HttpAction::Json { status: 403, .. }))
        ));
        let valid_upload_hdr = ParsedHttpHeaders {
            csrf_token: CSRF,
            ..upload_hdr
        };
        #[cfg(not(feature = "ota"))]
        assert!(matches!(
            handle_ota_upload_begin(&valid_upload_hdr, &[], 11, &mut body),
            Some(Err(HttpAction::Json { status: 409, .. }))
        ));
        #[cfg(feature = "ota")]
        assert!(matches!(
            handle_ota_upload_begin(&valid_upload_hdr, &[], 11, &mut body),
            Some(Err(HttpAction::Json { status: 400, .. })) // No registered OTA Flash in unit mock.
        ));

        let dashboard = request(HttpMethod::Get, "/", SESSION, "", "");
        assert!(matches!(
            handle_http_request(&dashboard, 11, &mut body),
            HttpAction::HtmlPage { .. }
        ));
        with_iot_state(|state| {
            assert_eq!(state.pending_visit_publish, cfg!(feature = "mqtt"));
            state.session_active = false;
        });
        let login = request(HttpMethod::Get, "/login", "", "", "");
        assert!(matches!(
            handle_http_request(&login, 11, &mut body),
            HttpAction::HtmlPage { .. }
        ));
    }
}
