use gienah_iot_server::{config::ServerConfig, start_server};
use reqwest::{header, Client, Response, StatusCode};
use serde_json::{json, Value};
use std::{fs, path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const ORIGINAL: &str = "123456";
const PASSWORD: &str = "RestartIntegration2026";
const NEW_PASSWORD: &str = "ChangedIntegration2026";

struct Login {
    cookie: String,
    csrf: String,
}

async fn login_response(http: &Client, base: &str, password: &str) -> Response {
    http.post(format!("{base}/api/auth/login"))
        .json(&json!({"username":"admin","password":password}))
        .send()
        .await
        .unwrap()
}

async fn login(http: &Client, base: &str, password: &str) -> Login {
    let response = login_response(http, base, password)
        .await
        .error_for_status()
        .unwrap();
    let cookie_header = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie_header.contains("HttpOnly"));
    assert!(cookie_header.contains("SameSite=Strict"));
    assert!(cookie_header.contains("Max-Age=3600"));
    let cookie = cookie_header.split(';').next().unwrap().to_owned();
    let value: Value = response.json().await.unwrap();
    Login {
        cookie,
        csrf: value["csrfToken"].as_str().unwrap().to_owned(),
    }
}

async fn change_password(
    http: &Client,
    base: &str,
    login: &Login,
    from: &str,
    to: &str,
) -> StatusCode {
    http.post(format!("{base}/api/auth/password"))
        .header(header::COOKIE, &login.cookie)
        .header("X-CSRF-Token", &login.csrf)
        .json(&json!({"oldPassword": from, "newPassword": to, "confirmPassword": to}))
        .send()
        .await
        .unwrap()
        .status()
}

async fn stats(http: &Client, base: &str, login: &Login) -> StatusCode {
    http.get(format!("{base}/api/stats"))
        .header(header::COOKIE, &login.cookie)
        .send()
        .await
        .unwrap()
        .status()
}

async fn logout(http: &Client, base: &str, login: &Login) -> Response {
    http.post(format!("{base}/api/auth/logout"))
        .header(header::COOKIE, &login.cookie)
        .header("X-CSRF-Token", &login.csrf)
        .send()
        .await
        .unwrap()
}

fn store_config(path: &Path) -> ServerConfig {
    let mut config = ServerConfig::for_test();
    config.auth_store_path = Some(path.to_owned());
    config
}

fn client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap()
}

#[tokio::test]
async fn login_survives_restart_without_extending_expiry_and_revocation_is_durable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.json");
    let config = store_config(&path);
    let http = client();
    let server = start_server(config.clone()).await.unwrap();
    let base = format!("http://{}", server.http_addr);
    let first = login(&http, &base, ORIGINAL).await;
    let old_default_session = login(&http, &base, ORIGINAL).await;
    assert_eq!(stats(&http, &base, &first).await, StatusCode::FORBIDDEN);
    assert_eq!(
        change_password(&http, &base, &first, ORIGINAL, PASSWORD).await,
        StatusCode::OK
    );
    assert_eq!(
        stats(&http, &base, &old_default_session).await,
        StatusCode::UNAUTHORIZED
    );
    let other = login(&http, &base, PASSWORD).await;
    let raw = fs::read_to_string(&path).unwrap();
    let before: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(before["sessions"].as_object().unwrap().len(), 2);
    for session in [&first, &other] {
        assert!(!raw.contains(session.cookie.split_once('=').unwrap().1));
        assert!(!raw.contains(&session.csrf));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    server.shutdown().await;

    let server = start_server(config.clone()).await.unwrap();
    let base = format!("http://{}", server.http_addr);
    for session in [&first, &other] {
        assert_eq!(stats(&http, &base, session).await, StatusCode::OK);
        let me: Value = http
            .get(format!("{base}/api/auth/me"))
            .header(header::COOKIE, &session.cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(me["authenticated"], true);
        assert_eq!(me["csrfToken"], session.csrf);
    }
    let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(before["sessions"], after["sessions"]);
    assert_eq!(
        stats(&http, &base, &old_default_session).await,
        StatusCode::UNAUTHORIZED
    );
    let persisted_digest = before["sessions"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    let hash_as_cookie = Login {
        cookie: format!("IOTSESSID={persisted_digest}"),
        csrf: first.csrf.clone(),
    };
    assert_eq!(
        stats(&http, &base, &hash_as_cookie).await,
        StatusCode::UNAUTHORIZED
    );
    let wrong = Login {
        cookie: first.cookie.clone(),
        csrf: "incorrect".into(),
    };
    assert_eq!(
        logout(&http, &base, &wrong).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        change_password(&http, &base, &first, PASSWORD, NEW_PASSWORD).await,
        StatusCode::OK
    );
    assert_eq!(stats(&http, &base, &other).await, StatusCode::UNAUTHORIZED);
    let current = login(&http, &base, NEW_PASSWORD).await;
    let logout_response = logout(&http, &base, &first).await;
    assert_eq!(logout_response.status(), StatusCode::OK);
    assert!(logout_response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
    server.shutdown().await;

    let server = start_server(config.clone()).await.unwrap();
    let base = format!("http://{}", server.http_addr);
    for session in [&first, &other] {
        assert_eq!(stats(&http, &base, session).await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(stats(&http, &base, &current).await, StatusCode::OK);
    server.shutdown().await;

    // Simulate a restart after the remaining original TTL has elapsed.
    let mut stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for session in stored["sessions"].as_object_mut().unwrap().values_mut() {
        session["issuedAtMs"] = json!(1_000u64);
        session["expiresAtMs"] = json!(3_601_000u64);
    }
    fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
    let server = start_server(config).await.unwrap();
    let base = format!("http://{}", server.http_addr);
    assert_eq!(
        stats(&http, &base, &current).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_response(&http, &base, ORIGINAL).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_response(&http, &base, NEW_PASSWORD).await.status(),
        StatusCode::OK
    );
    server.shutdown().await;
}

#[tokio::test]
async fn persistence_failure_does_not_report_login_logout_or_password_change_success() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.json");
    let config = store_config(&path);
    let http = client();
    let server = start_server(config.clone()).await.unwrap();
    let base = format!("http://{}", server.http_addr);
    let first = login(&http, &base, ORIGINAL).await;
    assert_eq!(
        change_password(&http, &base, &first, ORIGINAL, PASSWORD).await,
        StatusCode::OK
    );

    // A path replacement with a directory makes the atomic rename fail even
    // when the integration test runs as a privileged local account.
    let backup = dir.path().join("saved.json");
    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();
    let response = login_response(&http, &base, PASSWORD).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(response.headers().get(header::SET_COOKIE).is_none());
    assert_eq!(
        logout(&http, &base, &first).await.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(
        change_password(&http, &base, &first, PASSWORD, NEW_PASSWORD).await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(stats(&http, &base, &first).await, StatusCode::OK);
    fs::remove_dir(&path).unwrap();
    fs::rename(&backup, &path).unwrap();
    server.shutdown().await;

    let server = start_server(config).await.unwrap();
    let base = format!("http://{}", server.http_addr);
    assert_eq!(stats(&http, &base, &first).await, StatusCode::OK);
    assert_eq!(
        login_response(&http, &base, NEW_PASSWORD).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_response(&http, &base, PASSWORD).await.status(),
        StatusCode::OK
    );
    server.shutdown().await;
}

#[tokio::test]
async fn auth_store_reads_legacy_credentials_and_damaged_sessions_never_reset_password() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.json");
    let config = store_config(&path);
    let http = client();
    let server = start_server(config.clone()).await.unwrap();
    let base = format!("http://{}", server.http_addr);
    let first = login(&http, &base, ORIGINAL).await;
    assert_eq!(
        change_password(&http, &base, &first, ORIGINAL, PASSWORD).await,
        StatusCode::OK
    );
    server.shutdown().await;
    let mut stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    stored.as_object_mut().unwrap().remove("sessions");
    stored.as_object_mut().unwrap().remove("sessionUser");
    fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
    let server = start_server(config.clone()).await.unwrap();
    let base = format!("http://{}", server.http_addr);
    assert_eq!(stats(&http, &base, &first).await, StatusCode::UNAUTHORIZED);
    let second = login(&http, &base, PASSWORD).await;
    assert_eq!(stats(&http, &base, &second).await, StatusCode::OK);
    server.shutdown().await;
    stored["sessionUser"] = json!("admin");
    stored["sessions"] = json!({"invalid": "bad session data"});
    fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
    let server = start_server(config.clone()).await.unwrap();
    let base = format!("http://{}", server.http_addr);
    assert_eq!(stats(&http, &base, &second).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        login_response(&http, &base, ORIGINAL).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_response(&http, &base, PASSWORD).await.status(),
        StatusCode::OK
    );
    server.shutdown().await;
    fs::write(&path, b"invalid JSON").unwrap();
    assert!(start_server(config).await.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"invalid JSON");
}

#[tokio::test]
async fn shutdown_drains_open_sse_and_connected_and_unconnected_mqtt_clients() {
    let server = start_server(ServerConfig::for_test()).await.unwrap();
    let addr = server.http_addr;
    let mqtt_addr = server.mqtt_addr;
    let base = format!("http://{addr}");
    let http = client();
    let first = login(&http, &base, ORIGINAL).await;
    assert_eq!(
        change_password(&http, &base, &first, ORIGINAL, PASSWORD).await,
        StatusCode::OK
    );
    let mut sse = http
        .get(format!("{base}/api/events/stream"))
        .header(header::COOKIE, &first.cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(sse.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
    server.state.notify("shutdown-verify", None);
    let event = timeout(Duration::from_secs(1), sse.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&event).contains("shutdown-verify"));

    let mut pending_mqtt = TcpStream::connect(mqtt_addr).await.unwrap();
    pending_mqtt.write_all(&[0x10]).await.unwrap(); // incomplete CONNECT
    let mut connected_mqtt = TcpStream::connect(mqtt_addr).await.unwrap();
    // CONNECT, MQTT 3.1.1, clean session, 20s keepalive, "shutdown-test".
    let id = b"shutdown-test";
    let mut connect = vec![
        0x10,
        (12 + id.len()) as u8,
        0,
        4,
        b'M',
        b'Q',
        b'T',
        b'T',
        4,
        2,
        0,
        20,
        0,
        id.len() as u8,
    ];
    connect.extend_from_slice(id);
    connected_mqtt.write_all(&connect).await.unwrap();
    let mut ack = [0u8; 4];
    timeout(Duration::from_secs(1), connected_mqtt.read_exact(&mut ack))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ack, [0x20, 0x02, 0, 0]);
    let publisher = server.state.publisher().unwrap();
    let state = std::sync::Arc::downgrade(&server.state);

    timeout(Duration::from_secs(1), server.shutdown())
        .await
        .expect("shutdown must drain live SSE and MQTT without waiting for keepalive");
    assert!(timeout(Duration::from_secs(1), sse.chunk())
        .await
        .unwrap()
        .unwrap()
        .is_none());
    for stream in [&mut pending_mqtt, &mut connected_mqtt] {
        let result = timeout(Duration::from_secs(1), stream.read(&mut [0u8; 1]))
            .await
            .unwrap();
        assert!(matches!(result, Ok(0) | Err(_)));
    }
    assert!(TcpStream::connect(addr).await.is_err());
    assert!(TcpStream::connect(mqtt_addr).await.is_err());
    assert!(publisher
        .publish_command("internal/after-stop", bytes::Bytes::new())
        .is_err());
    drop(publisher);
    assert!(
        state.upgrade().is_none(),
        "shutdown must release the broker / AppState cycle"
    );
}

#[tokio::test]
async fn incomplete_http_upload_cannot_hold_server_open_past_shutdown_grace() {
    let server = start_server(ServerConfig::for_test()).await.unwrap();
    let mut stream = TcpStream::connect(server.http_addr).await.unwrap();
    stream.write_all(b"POST /api/auth/login HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 200\r\n\r\n{").await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    timeout(Duration::from_secs(3), server.shutdown())
        .await
        .expect("shutdown deadline");
    let mut remaining = Vec::new();
    assert!(
        timeout(Duration::from_secs(1), stream.read_to_end(&mut remaining))
            .await
            .is_ok()
    );
}

#[test]
fn sessions_are_bounded_and_in_memory_configuration_is_isolated() {
    use gienah_iot_server::auth::{AuthService, LoginOutcome};
    let auth = AuthService::new("admin".into(), ORIGINAL.into(), None).unwrap();
    let session = || match auth.login(Some("admin"), Some(ORIGINAL)) {
        LoginOutcome::Success { session_id, .. } => session_id,
        _ => panic!("login failed"),
    };
    let first = session();
    let second = AuthService::new("admin".into(), ORIGINAL.into(), None).unwrap();
    assert!(second.get_session(Some(&first)).is_none());
    let mut last = String::new();
    for _ in 0..64 {
        last = session();
    }
    assert!(auth.get_session(Some(&first)).is_none());
    assert!(auth.get_session(Some(&last)).is_some());
}

#[test]
fn sessions_are_scoped_to_the_configured_admin_identity() {
    use gienah_iot_server::auth::{AuthService, LoginOutcome};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.json");
    let auth = AuthService::new("admin".into(), ORIGINAL.into(), Some(path.clone())).unwrap();
    let first = match auth.login(Some("admin"), Some(ORIGINAL)) {
        LoginOutcome::Success { session_id, .. } => session_id,
        _ => panic!("login failed"),
    };
    drop(auth);
    let renamed = AuthService::new("operator".into(), ORIGINAL.into(), Some(path)).unwrap();
    assert!(renamed.get_session(Some(&first)).is_none());
    assert!(matches!(
        renamed.login(Some("admin"), Some(ORIGINAL)),
        LoginOutcome::InvalidCredentials
    ));
    assert!(matches!(
        renamed.login(Some("operator"), Some(ORIGINAL)),
        LoginOutcome::Success { .. }
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn standalone_process_exits_on_sigint_and_sigterm_with_open_sse() {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::process::Command;

    for signal in ["INT", "TERM"] {
        let dir = tempfile::tempdir().unwrap();
        let mut server = Command::new(env!("CARGO_BIN_EXE_gienah-iot-server"))
            .env("GIENAH_HTTP_ADDR", "127.0.0.1:0")
            .env("GIENAH_MQTT_ADDR", "127.0.0.1:0")
            .env("GIENAH_ADMIN_USER", "admin")
            .env("GIENAH_DEFAULT_PASSWORD", ORIGINAL)
            .env("GIENAH_AUTH_STORE", "")
            .env("GIENAH_PANEL_STORE", "")
            .env("GIENAH_FRONTEND_DIST", dir.path())
            .env("RUST_LOG", "gienah_iot_server=info")
            .env("NO_COLOR", "1")
            .current_dir(dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(server.stdout.take().unwrap()).lines();
        let (base, mqtt_addr) = timeout(Duration::from_secs(5), async {
            while let Some(line) = stdout.next_line().await.unwrap() {
                if let Some((http, mqtt)) = line
                    .split_once("Ready | HTTP API: ")
                    .and_then(|(_, rest)| rest.split_once(" | MQTT 3.1.1 Broker: tcp://"))
                {
                    return (
                        http.to_owned(),
                        mqtt.parse::<std::net::SocketAddr>().unwrap(),
                    );
                }
            }
            panic!("server exited before ready");
        })
        .await
        .expect("loopback server did not start");
        let http = client();
        let first = login(&http, &base, ORIGINAL).await;
        assert_eq!(
            change_password(&http, &base, &first, ORIGINAL, PASSWORD).await,
            StatusCode::OK
        );
        let mut sse = http
            .get(format!("{base}/api/events/stream"))
            .header(header::COOKIE, &first.cookie)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(sse.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream"));
        let mut incomplete_mqtt = TcpStream::connect(mqtt_addr).await.unwrap();
        incomplete_mqtt.write_all(&[0x10]).await.unwrap();
        let pid = server.id().unwrap().to_string();
        assert!(Command::new("kill")
            .args(["-s", signal, &pid])
            .status()
            .await
            .unwrap()
            .success());
        let exit = timeout(Duration::from_secs(3), server.wait())
            .await
            .expect("real server shutdown stalled")
            .unwrap();
        assert!(exit.success(), "{signal} should exit successfully");
        assert!(timeout(Duration::from_secs(1), sse.chunk())
            .await
            .unwrap()
            .unwrap()
            .is_none());
        assert!(matches!(
            timeout(Duration::from_secs(1), incomplete_mqtt.read(&mut [0u8; 1]))
                .await
                .unwrap(),
            Ok(0) | Err(_)
        ));
    }
}
