use crate::auth::{extract_cookie_value, LoginOutcome, PasswordChangeError, SESSION_COOKIE};
use crate::models::{
    ChangePasswordRequest, CommandRecord, DeviceStatus, DeviceVisitsResponse, DiagnosticsSnapshot,
    EventRecord, FirmwareSummary, LedControlRequest, LoginRequest, OtaJobView, OtaUpgradeRequest,
    StatsResponse, WifiConfigRequest, WifiProbeSnapshot,
};
use crate::panel::models::{
    EventQuery, HistoryPoint, Identity, LinkEventRecord, LinkView, MinutePoint, Page, PageQuery,
    PanelCommand, PanelView,
};
use crate::panel::vision::{VisionCommandReply, VisionView};
use crate::services::{resolve_lan_base_url, ApiError, AppState};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Extension, Multipart, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio_stream::wrappers::{BroadcastStream, WatchStream};
use tokio_stream::StreamExt;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

pub fn build_router(
    state: Arc<AppState>,
    frontend_dist_dir: Option<PathBuf>,
    shutdown: watch::Receiver<bool>,
) -> Router {
    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("http://localhost:5173"),
            HeaderValue::from_static("http://127.0.0.1:5173"),
            HeaderValue::from_static("http://localhost:5174"),
            HeaderValue::from_static("http://127.0.0.1:5174"),
            HeaderValue::from_static("http://localhost:3000"),
            HeaderValue::from_static("http://127.0.0.1:3000"),
            HeaderValue::from_static("http://localhost:4173"),
            HeaderValue::from_static("http://127.0.0.1:4173"),
        ])
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::COOKIE,
            HeaderName::from_static("x-csrf-token"),
        ])
        .allow_credentials(true);

    let api = Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/me", get(auth_me))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/password", post(auth_change_password))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/events/stream", get(sse_events))
        .route("/api/stats", get(get_stats))
        .route("/api/devices", get(get_devices))
        .route("/api/devices/presence", get(all_presence))
        .route("/api/devices/{device_id}/visits", get(get_device_visits))
        .route("/api/devices/{device_id}/status", get(device_status))
        .route("/api/devices/{device_id}/led", post(control_led))
        .route("/api/devices/{device_id}/commands", get(command_history))
        .route("/api/devices/{device_id}/panel", get(panel_snapshot))
        .route("/api/devices/{device_id}/panel/history", get(panel_history))
        .route(
            "/api/devices/{device_id}/panel/history/minute",
            get(panel_minute_history),
        )
        .route(
            "/api/devices/{device_id}/panel/commands",
            get(panel_commands),
        )
        .route(
            "/api/devices/{device_id}/panel/brightness",
            post(panel_brightness),
        )
        .route(
            "/api/devices/{device_id}/panel/vision",
            get(panel_vision).post(panel_vision_command),
        )
        .route("/api/devices/{device_id}/link", get(panel_link))
        .route("/api/devices/{device_id}/link/events", get(panel_events))
        .route("/api/devices/{device_id}/self-test", post(self_test))
        .route("/api/devices/{device_id}/reboot", post(reboot_device))
        .route(
            "/api/devices/{device_id}/diagnostics/refresh",
            post(refresh_diagnostics),
        )
        .route("/api/devices/{device_id}/diagnostics", get(get_diagnostics))
        .route("/api/devices/{device_id}/events", get(get_events))
        .route(
            "/api/ota/firmware",
            get(list_firmwares).post(upload_firmware),
        )
        .route("/api/ota/firmware/{firmware_id}", delete(delete_firmware))
        .route(
            "/api/ota/devices/{device_id}/upgrade",
            post(trigger_upgrade),
        )
        .route("/api/ota/jobs", get(list_ota_jobs))
        .route("/api/ota/download/{job_id}", get(download_firmware))
        .route("/api/wifi/{device_id}", get(get_wifi_snapshot))
        .route("/api/wifi/{device_id}/scan", post(trigger_wifi_scan))
        .route("/api/wifi/{device_id}/config", post(update_wifi_config))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            auth_guard,
        ))
        .with_state(state);

    let router = if let Some(dist) = frontend_dist_dir.filter(|p| p.join("index.html").is_file()) {
        let index = dist.join("index.html");
        api.fallback_service(ServeDir::new(dist).not_found_service(ServeFile::new(index)))
    } else {
        api
    };

    router.layer(Extension(shutdown)).layer(cors)
}

async fn auth_guard(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if req.method() == Method::OPTIONS {
        return Ok(next.run(req).await);
    }

    let path = req.uri().path();
    if !path.starts_with("/api/")
        || path == "/api/health"
        || path == "/api/auth/login"
        || path == "/api/auth/me"
        || path.starts_with("/api/ota/download/")
    {
        return Ok(next.run(req).await);
    }

    let cookie_hdr = req
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok());
    let session_id = extract_cookie_value(cookie_hdr, SESSION_COOKIE).map(str::to_string);

    let Some(session) = state.auth.get_session(session_id.as_deref()) else {
        return Err(ApiError::Unauthorized("请先登录".to_string()));
    };

    if !session.password_changed && path != "/api/auth/password" && path != "/api/auth/logout" {
        return Err(ApiError::Forbidden("请先修改默认密码".to_string()));
    }

    let safe_method = matches!(
        req.method(),
        &Method::GET | &Method::HEAD | &Method::OPTIONS
    );
    if !safe_method {
        let csrf = req
            .headers()
            .get("X-CSRF-Token")
            .and_then(|v| v.to_str().ok());
        if !state.auth.is_valid_csrf(session_id.as_deref(), csrf) {
            return Err(ApiError::Forbidden("安全校验失败，请刷新页面".to_string()));
        }
    }

    Ok(next.run(req).await)
}

// ============================================================================
// Health & Authentication Handlers
// ============================================================================

async fn health() -> Json<Value> {
    Json(json!({ "status": "UP", "engine": "axum-tokio-rust" }))
}

async fn auth_me(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<Value> {
    let cookie_hdr = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    let session_id = extract_cookie_value(cookie_hdr, SESSION_COOKIE);
    if let Some(sess) = state.auth.get_session(session_id) {
        Json(json!({
            "authenticated": true,
            "passwordChanged": sess.password_changed,
            "csrfToken": sess.csrf_token,
        }))
    } else {
        Json(json!({
            "authenticated": false,
            "passwordChanged": state.auth.is_password_changed(),
        }))
    }
}

async fn auth_login(
    State(state): State<Arc<AppState>>,
    Json(body): Json<LoginRequest>,
) -> Result<Response, ApiError> {
    match state
        .auth
        .login(body.username.as_deref(), body.password.as_deref())
    {
        LoginOutcome::Locked => Err(ApiError::TooManyRequests(
            "登录失败次数过多，请一分钟后再试".to_string(),
        )),
        LoginOutcome::StorageUnavailable => {
            Err(ApiError::Internal("认证存储暂不可用，请重试".into()))
        }
        LoginOutcome::InvalidCredentials => {
            Err(ApiError::Unauthorized("账号或密码不正确".to_string()))
        }
        LoginOutcome::Success {
            session_id,
            csrf_token,
            password_changed,
        } => {
            let cookie = format!(
                "{}={}; Path=/; Max-Age=3600; HttpOnly; SameSite=Strict",
                SESSION_COOKIE, session_id
            );
            let payload = json!({
                "ok": true,
                "csrfToken": csrf_token,
                "passwordChanged": password_changed,
                "redirect": if password_changed { "/" } else { "/change-password" },
            });
            let mut resp = (StatusCode::OK, Json(payload)).into_response();
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert(header::SET_COOKIE, val);
            }
            Ok(resp)
        }
    }
}

async fn auth_change_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordRequest>,
) -> Result<Json<Value>, ApiError> {
    let cookie_hdr = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    let session_id = extract_cookie_value(cookie_hdr, SESSION_COOKIE);
    state
        .auth
        .change_password(
            session_id,
            body.old_password.as_deref(),
            body.new_password.as_deref(),
            body.confirm_password.as_deref(),
        )
        .map_err(|error| match error {
            PasswordChangeError::Invalid(message) => ApiError::BadRequest(message),
            PasswordChangeError::SessionExpired => {
                ApiError::Unauthorized("登录会话已失效，请重新登录".into())
            }
            PasswordChangeError::StorageUnavailable => {
                ApiError::Internal("认证存储暂不可用，请重试".into())
            }
        })?;
    Ok(Json(json!({ "ok": true, "redirect": "/" })))
}

async fn auth_logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let cookie_hdr = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    let session_id = extract_cookie_value(cookie_hdr, SESSION_COOKIE);
    state
        .auth
        .logout(session_id)
        .map_err(|_| ApiError::Internal("注销未能保存，请重试".into()))?;

    let clear_cookie = format!(
        "{}=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict",
        SESSION_COOKIE
    );
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&clear_cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    Ok(resp)
}

// ============================================================================
// Real-Time Server-Sent Events (SSE) Stream for React Frontend
// ============================================================================

async fn sse_events(
    State(state): State<Arc<AppState>>,
    Extension(shutdown): Extension<watch::Receiver<bool>>,
    headers: HeaderMap,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let rx = state.sse_tx.subscribe();
    let sid = extract_cookie_value(
        headers.get(header::COOKIE).and_then(|v| v.to_str().ok()),
        SESSION_COOKIE,
    )
    .map(str::to_owned);
    let events = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(ev) => serde_json::to_string(&ev)
            .ok()
            .map(|data| Ok(Event::default().event("iot-update").data(data))),
        Err(_) => None,
    });
    // Keep-alive comments must stop too: end the stream as soon as the
    // shared shutdown signal arrives, even without any device broadcasts.
    let stop = WatchStream::new(shutdown)
        .filter(|stopped| *stopped)
        .map(|_| None);
    let stream = stop
        .merge(events.map(move |event| {
            // Logout, expiry and password changes revoke access to subsequent
            // broadcasts even when an EventSource connection is still open.
            state
                .auth
                .get_session(sid.as_deref())
                .filter(|session| session.password_changed)
                .map(|_| event)
        }))
        .take_while(Option::is_some)
        .filter_map(|item| item);
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    )
}

// ============================================================================
// Device Visits, Presence, Control & Diagnostics Handlers
// ============================================================================

async fn get_stats(State(state): State<Arc<AppState>>) -> Json<StatsResponse> {
    Json(state.visits.get_global_stats())
}

async fn get_devices(State(state): State<Arc<AppState>>) -> Json<Vec<DeviceVisitsResponse>> {
    Json(state.visits.get_all_devices())
}

async fn get_device_visits(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<DeviceVisitsResponse>, ApiError> {
    state
        .visits
        .get_device_visits(&device_id)
        .map(Json)
        .ok_or_else(|| ApiError::NotFound("未找到设备访问统计".to_string()))
}

async fn all_presence(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<DeviceStatus>>, ApiError> {
    let mut devices = state.presence.get_all_statuses();
    for (device, last_seen, boot) in state.panel.known_devices()? {
        if !devices.iter().any(|d| d.device_id == device) {
            devices.push(historical_presence(device, last_seen, boot));
        }
    }
    devices.sort_by(|a, b| a.device_id.cmp(&b.device_id));
    Ok(Json(devices))
}

fn historical_presence(
    device_id: String,
    last_seen: chrono::DateTime<chrono::Utc>,
    boot: u32,
) -> DeviceStatus {
    // Only identity and the last known receipt time survive in the paired
    // store. Do not infer online state or the radio's hardware diagnostics.
    DeviceStatus {
        device_id,
        online: false,
        boot_id: Some(format!("boot-{boot:08x}")),
        target_model: "unknown".into(),
        firmware_version: "unknown".into(),
        firmware_tag: String::new(),
        build_time: String::new(),
        runtime_mode: None,
        cpu_freq_mhz: None,
        free_heap: None,
        led_state: "UNKNOWN".into(),
        free_sketch_space: 0,
        rssi: None,
        last_online_at: Some(last_seen),
        updated_at: last_seen,
    }
}

async fn device_status(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<DeviceStatus>, ApiError> {
    if let Some(status) = state.presence.get_status(&device_id) {
        return Ok(Json(status));
    }
    state
        .panel
        .known_device(&device_id)?
        .map(|(last_seen, boot)| Json(historical_presence(device_id, last_seen, boot)))
        .ok_or_else(|| ApiError::NotFound("设备未注册上线".to_string()))
}

async fn control_led(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Json(body): Json<LedControlRequest>,
) -> Result<Json<CommandRecord>, ApiError> {
    let publisher = state.publisher()?;
    let rec = state.control.send_led_command(
        &state.presence,
        publisher.as_ref(),
        &device_id,
        body.action.as_deref(),
        body.interval_ms,
    )?;
    state.notify("command", Some(device_id));
    Ok(Json(rec))
}

async fn command_history(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Json<Vec<CommandRecord>> {
    Json(state.control.get_history(&device_id))
}

async fn panel_snapshot(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<PanelView>, ApiError> {
    state.panel.snapshot(&device_id).map(Json)
}

async fn panel_link(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<LinkView>, ApiError> {
    state.panel.link(&device_id).map(Json)
}

async fn panel_history(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Page<HistoryPoint>>, ApiError> {
    state.panel.history(&device_id, &query).map(Json)
}

async fn panel_minute_history(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Page<MinutePoint>>, ApiError> {
    state.panel.minute_history(&device_id, &query).map(Json)
}

async fn panel_events(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Query(query): Query<EventQuery>,
) -> Result<Json<Page<LinkEventRecord>>, ApiError> {
    state.panel.events(&device_id, &query).map(Json)
}

async fn panel_commands(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Page<PanelCommand>>, ApiError> {
    state.panel.commands(&device_id, &query).map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrightnessRequest {
    value: i64,
    #[serde(default, deserialize_with = "deserialize_expected_identity")]
    expected_identity: Option<Identity>,
}

// Optional omission preserves the original API. If the field is present,
// deserialize a complete object directly so JSON null is not equivalent to
// omission. Keep this strictness local to HTTP: wire Identity is flattened
// into several MQTT DTOs.
fn deserialize_expected_identity<'de, D>(deserializer: D) -> Result<Option<Identity>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct ExpectedIdentity {
        gateway_boot: u32,
        panel_boot: u32,
        session: u32,
    }

    struct IdentityObject;

    impl<'de> serde::de::Visitor<'de> for IdentityObject {
        type Value = Identity;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an object with gatewayBoot, panelBoot and session")
        }

        fn visit_map<A>(self, map: A) -> Result<Identity, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let expected =
                ExpectedIdentity::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
            Ok(Identity {
                gateway_boot: expected.gateway_boot,
                panel_boot: expected.panel_boot,
                session: expected.session,
            })
        }
    }

    // Deserializing a derived struct directly can also accept a positional
    // JSON array. Require an object while retaining duplicate-key checks.
    deserializer.deserialize_map(IdentityObject).map(Some)
}

async fn panel_brightness(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Json(body): Json<BrightnessRequest>,
) -> Result<(StatusCode, Json<PanelCommand>), ApiError> {
    if !(0..=100).contains(&body.value) {
        return Err(ApiError::BadRequest("亮度必须为 0 到 100 的整数".into()));
    }
    let publisher = state.publisher()?;
    let result = state.panel.submit(
        publisher.as_ref(),
        &device_id,
        body.value as u8,
        body.expected_identity,
    );
    // A queueing failure may also have persisted an uncertain command outcome.
    state.notify("panel-command", Some(device_id.clone()));
    state.notify("link-events", Some(device_id));
    result.map(|cmd| (StatusCode::ACCEPTED, Json(cmd)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VisionCommandRequest {
    action: String,
    #[serde(default)]
    uid: u8,
    #[serde(default, deserialize_with = "deserialize_expected_identity")]
    expected_identity: Option<Identity>,
}

async fn panel_vision(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<VisionView>, ApiError> {
    state.panel.vision(&device_id).map(Json)
}

async fn panel_vision_command(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Json(body): Json<VisionCommandRequest>,
) -> Result<(StatusCode, Json<VisionCommandReply>), ApiError> {
    let publisher = state.publisher()?;
    let reply = state.panel.submit_vision(
        publisher.as_ref(),
        &device_id,
        &body.action,
        body.uid,
        body.expected_identity,
    )?;
    state.notify("link-events", Some(device_id.clone()));
    state.notify("vision", Some(device_id));
    Ok((StatusCode::ACCEPTED, Json(reply)))
}

async fn self_test(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<CommandRecord>, ApiError> {
    let publisher = state.publisher()?;
    let rec = state.control.send_system_command(
        &state.presence,
        publisher.as_ref(),
        &device_id,
        "SELF_TEST",
    )?;
    state.notify("command", Some(device_id));
    Ok(Json(rec))
}

async fn reboot_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<CommandRecord>, ApiError> {
    let publisher = state.publisher()?;
    let rec = state.control.send_system_command(
        &state.presence,
        publisher.as_ref(),
        &device_id,
        "REBOOT",
    )?;
    state.notify("command", Some(device_id));
    Ok(Json(rec))
}

async fn refresh_diagnostics(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<CommandRecord>, ApiError> {
    let publisher = state.publisher()?;
    let rec = state.control.send_system_command(
        &state.presence,
        publisher.as_ref(),
        &device_id,
        "DIAG_SYNC",
    )?;
    state.notify("command", Some(device_id));
    Ok(Json(rec))
}

async fn get_diagnostics(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<DiagnosticsSnapshot>, ApiError> {
    state
        .diagnostics
        .get_diagnostics(&device_id)
        .map(Json)
        .ok_or_else(|| ApiError::NotFound("暂无设备诊断快照".to_string()))
}

async fn get_events(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Json<Vec<EventRecord>> {
    Json(state.diagnostics.get_events(&device_id))
}

// ============================================================================
// OTA Firmware Repository, Container Validation & Token Download Handlers
// ============================================================================

async fn list_firmwares(State(state): State<Arc<AppState>>) -> Json<Vec<FirmwareSummary>> {
    Json(state.ota.list_firmwares())
}

async fn upload_firmware(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Result<Json<FirmwareSummary>, ApiError> {
    let mut file_bytes: Option<Bytes> = None;
    let mut filename: Option<String> = None;
    let mut version: Option<String> = None;
    let mut target_model: Option<String> = None;
    let mut notes: Option<String> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::BadRequest(format!("表单解析失败: {}", e)))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                filename = field.file_name().map(str::to_string);
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| ApiError::BadRequest(format!("读取固件文件失败: {}", e)))?;
                file_bytes = Some(data);
            }
            "version" => {
                version = field.text().await.ok();
            }
            "targetModel" => {
                target_model = field.text().await.ok();
            }
            "notes" => {
                notes = field.text().await.ok();
            }
            _ => {}
        }
    }

    let bytes = file_bytes.ok_or_else(|| ApiError::BadRequest("请选择固件文件".to_string()))?;
    let fname = filename.unwrap_or_else(|| "firmware.bin".to_string());
    let summary = state
        .ota
        .upload_firmware(fname, bytes, version, target_model, notes)?;
    state.notify("firmware", None);
    Ok(Json(summary))
}

async fn delete_firmware(
    State(state): State<Arc<AppState>>,
    Path(firmware_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !state.ota.delete_firmware(&firmware_id) {
        return Err(ApiError::NotFound("固件不存在".to_string()));
    }
    state.notify("firmware", None);
    Ok(Json(json!({ "ok": true })))
}

async fn trigger_upgrade(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<OtaUpgradeRequest>,
) -> Result<Json<OtaJobView>, ApiError> {
    let publisher = state.publisher()?;
    let req_host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let base_url = resolve_lan_base_url(body.download_host.as_deref(), req_host, state.http_port());
    let view = state.ota.trigger_upgrade(
        &state.presence,
        &state.diagnostics,
        publisher.as_ref(),
        &device_id,
        &body.firmware_id,
        &base_url,
    )?;
    state.notify("ota", Some(device_id));
    Ok(Json(view))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JobsQuery {
    device_id: Option<String>,
}

async fn list_ota_jobs(
    State(state): State<Arc<AppState>>,
    Query(query): Query<JobsQuery>,
) -> Json<Vec<OtaJobView>> {
    Json(state.ota.list_jobs(query.device_id.as_deref()))
}

#[derive(Debug, Deserialize)]
struct DownloadQuery {
    token: Option<String>,
}

async fn download_firmware(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> Response {
    let Some(token) = query.token.as_deref() else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(fw) = state.ota.authorize_download(&job_id, token) else {
        return StatusCode::FORBIDDEN.into_response();
    };

    let disposition = format!("attachment; filename=\"{}\"", fw.summary.filename);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, fw.summary.size.to_string())
        .header(header::CONTENT_DISPOSITION, disposition)
        .header("x-MD5", fw.md5)
        .body(Body::from(fw.content))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// ============================================================================
// Wi-Fi Probe Handlers
// ============================================================================

async fn get_wifi_snapshot(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<WifiProbeSnapshot>, ApiError> {
    state
        .wifi_probe
        .get_snapshot(&device_id)
        .map(Json)
        .ok_or_else(|| ApiError::NotFound("暂无 Wi-Fi 扫描记录".to_string()))
}

async fn trigger_wifi_scan(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let publisher = state.publisher()?;
    let cmd_id = state
        .wifi_probe
        .trigger_scan(&state.presence, publisher.as_ref(), &device_id)?;
    Ok(Json(json!({ "ok": true, "commandId": cmd_id })))
}

async fn update_wifi_config(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Json(body): Json<WifiConfigRequest>,
) -> Result<Json<Value>, ApiError> {
    let publisher = state.publisher()?;
    let enabled = body.enabled.unwrap_or(true);
    let interval = body.interval_sec.unwrap_or(60);
    let cmd_id = state.wifi_probe.update_scan_config(
        &state.presence,
        publisher.as_ref(),
        &device_id,
        enabled,
        interval,
    )?;
    Ok(Json(json!({ "ok": true, "commandId": cmd_id })))
}
