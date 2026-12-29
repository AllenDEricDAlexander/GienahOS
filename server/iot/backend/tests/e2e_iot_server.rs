use gienah_iot_server::config::ServerConfig;
use gienah_iot_server::models::{
    CommandRecord, DeviceVisitsResponse, DiagnosticsSnapshot, FirmwareSummary, OtaJobView,
    StatsResponse, WifiProbeSnapshot,
};
use gienah_iot_server::start_server;
use reqwest::multipart::{Form, Part};
use reqwest::{Client, StatusCode};
use rumqttc::{AsyncClient, Event, LastWill, MqttOptions, Packet, QoS};
use serde_json::{json, Value};
use std::time::Duration;

fn build_gienah_container(magic: &[u8; 4], body_size: usize, corrupt_crc: bool) -> Vec<u8> {
    let mut out = vec![0u8; body_size + 16];
    out[0] = 0xE9;
    for (i, b) in out[1..body_size].iter_mut().enumerate() {
        *b = ((i + 1) & 0xFF) as u8;
    }
    let mut crc = crc32fast::hash(&out[..body_size]);
    if corrupt_crc {
        crc ^= 1;
    }
    out[body_size..body_size + 4].copy_from_slice(magic);
    out[body_size + 4..body_size + 8].copy_from_slice(&1u32.to_le_bytes());
    out[body_size + 8..body_size + 12].copy_from_slice(&(body_size as u32).to_le_bytes());
    out[body_size + 12..body_size + 16].copy_from_slice(&crc.to_le_bytes());
    out
}

#[tokio::test]
async fn full_end_to_end_rust_axum_mqtt_diagnostics_and_ota() {
    let server = start_server(ServerConfig::for_test())
        .await
        .expect("start server");
    let base = format!("http://{}", server.http_addr);

    let http = Client::builder()
        .cookie_store(true)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // 1. Unauthenticated request must return 401
    let unauth = http
        .get(format!("{}/api/stats", base))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // 2. Login with default admin / 123456
    let login_resp = http
        .post(format!("{}/api/auth/login", base))
        .json(&json!({ "username": "admin", "password": "123456" }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);
    let login_json: Value = login_resp.json().await.unwrap();
    let csrf = login_json["csrfToken"].as_str().unwrap().to_string();
    assert_eq!(login_json["passwordChanged"], Value::Bool(false));

    // Before changing default password, protected routes return 403
    let forbidden = http
        .get(format!("{}/api/stats", base))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    // Change default password with CSRF header
    let pwd_resp = http
        .post(format!("{}/api/auth/password", base))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({
            "oldPassword": "123456",
            "newPassword": "GienahRustReact2026",
            "confirmPassword": "GienahRustReact2026"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pwd_resp.status(), StatusCode::OK);

    // 3. Offline device LED control must return 409 Conflict
    let offline_led = http
        .post(format!("{}/api/devices/esp8266-001/led", base))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "action": "ON" }))
        .send()
        .await
        .unwrap();
    assert_eq!(offline_led.status(), StatusCode::CONFLICT);

    // 4. Connect simulated GienahOS ESP8266 via real external MQTT 3.1.1 client (rumqttc)
    let mut mqtt_opts = MqttOptions::new(
        "esp8266-001-99aa88bb",
        server.mqtt_addr.ip().to_string(),
        server.mqtt_addr.port(),
    );
    mqtt_opts.set_keep_alive(Duration::from_secs(20));
    mqtt_opts.set_clean_session(true);
    mqtt_opts.set_last_will(LastWill::new(
        "iot/devices/esp8266-001/status",
        r#"{"deviceId":"esp8266-001","online":false}"#,
        QoS::AtMostOnce,
        true,
    ));

    let (mqtt_client, mut eventloop) = AsyncClient::new(mqtt_opts, 32);
    let (cmd_rx_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();

    let pump = tokio::spawn(async move {
        while let Ok(ev) = eventloop.poll().await {
            if let Event::Incoming(Packet::Publish(p)) = ev {
                if p.topic == "iot/devices/esp8266-001/commands" {
                    if let Ok(v) = serde_json::from_slice::<Value>(&p.payload) {
                        let _ = cmd_rx_tx.send(v);
                    }
                }
            }
        }
    });

    mqtt_client
        .subscribe("iot/devices/esp8266-001/commands", QoS::AtMostOnce)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    let legacy_command = r#"{"commandId":"legacy-direct","type":"LED","action":"ON"}"#;
    mqtt_client
        .publish(
            "iot/devices/esp8266-001/commands",
            QoS::AtMostOnce,
            false,
            legacy_command,
        )
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(120), cmd_rx.recv())
            .await
            .is_err()
    );

    // Publish online status, visits, dual-heap diagnostics, event, and wifi scan
    mqtt_client
        .publish(
            "iot/devices/esp8266-001/status",
            QoS::AtMostOnce,
            true,
            r#"{"deviceId":"esp8266-001","online":true,"bootId":"boot-rust-1","targetModel":"NodeMCU-ESP8266-12E","firmwareVersion":"2.0.0-gienah","firmwareTag":"GIENAH-RUST-IOT","buildTime":"2026-12-25 Rust/GienahOS","runtimeMode":"sdk","cpuFreqMHz":160,"freeHeap":35840,"ledState":"OFF","freeSketchSpace":983040,"rssi":-50}"#,
        )
        .await
        .unwrap();

    // Historical gateway status omits panelLink. Its valid, live legacy
    // MQTT control path remains available to MQTT clients.
    mqtt_client
        .publish(
            "iot/devices/esp8266-001/commands",
            QoS::AtMostOnce,
            false,
            legacy_command,
        )
        .await
        .unwrap();
    let direct = tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(direct["commandId"], "legacy-direct");

    for disallowed in [
        r#"{"commandId":"bad1","type":"PANEL_BRIGHTNESS","value":60}"#,
        r#"{"commandId":"bad2","type":"PANEL_BRIGHTNESS","value":60}"#,
        r#"{"commandId":"bad3","type":"LED","type":"PANEL_BRIGHTNESS"}"#,
        r#"{"commandId":"bad4","type":"panel_brightness"}"#,
        r#"{"commandId":"bad5","type":"FUTURE"}"#,
        r#"{"commandId":"bad6","type":"LED","action":"ON","action":"OFF"}"#,
    ] {
        mqtt_client
            .publish(
                "iot/devices/esp8266-001/commands",
                QoS::AtMostOnce,
                false,
                disallowed,
            )
            .await
            .unwrap();
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(120), cmd_rx.recv())
            .await
            .is_err()
    );

    mqtt_client
        .publish(
            "iot/devices/esp8266-001/diagnostics",
            QoS::AtMostOnce,
            false,
            r#"{"deviceId":"esp8266-001","bootId":"boot-rust-1","targetModel":"NodeMCU-ESP8266-12E","firmwareVersion":"2.0.0-gienah","firmwareTag":"GIENAH-RUST-IOT","buildTime":"2026-12-25 Rust/GienahOS","chipId":"0x95A421","runtimeMode":"sdk","cpuFreqMHz":160,"heapSource":"sdk-dram","heapTotal":46080,"freeHeap":35840,"minFreeHeap":31744,"maxFreeBlockSize":34816,"heapFragmentation":3,"heapAllocFailures":0,"kernelHeapTotal":1024,"kernelHeapFree":1024,"kernelActiveAllocs":0,"activeTasks":0,"maxTasks":4,"taskStackBytes":0,"contextSwitches":0,"activeTimers":1,"maxTimers":4,"watchdogFeeds":0,"idleWaits":140,"onlineDevices":7,"mountedDevices":8,"flashSize":4194304,"sketchSize":427456,"freeSketchSpace":983040,"otaOffset":1048576,"otaStatus":"IDLE","configSeq":4,"configSector":"B","ip":"192.168.9.35","wifiSsid":"HomeWiFi","wifiChannel":6,"wifiScanCount":2,"pageVisits":6,"uptimeMs":92000,"rssi":-50,"ledState":"OFF","resetReason":"External Pin"}"#,
        )
        .await
        .unwrap();

    mqtt_client
        .publish(
            "iot/devices/esp8266-001/visits",
            QoS::AtMostOnce,
            false,
            r#"{"deviceId":"esp8266-001","bootId":"boot-rust-1","count":6,"path":"/","uptimeMs":92000}"#,
        )
        .await
        .unwrap();

    mqtt_client
        .publish(
            "iot/devices/esp8266-001/wifi-scan",
            QoS::AtMostOnce,
            false,
            r#"{"deviceId":"esp8266-001","connectedSsid":"HomeWiFi","connectedRssi":-50,"connectedChannel":6,"totalFound":1,"aps":[{"ssid":"HomeWiFi","bssid":"AA:BB:CC:DD:EE:FF","rssi":-50,"channel":6,"encryption":"WPA2_PSK"}]}"#,
        )
        .await
        .unwrap();

    // Poll until stats reflect 6 visits
    let mut total_visits = 0;
    for _ in 0..40 {
        let s: StatsResponse = http
            .get(format!("{}/api/stats", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if s.total_visits == 6 {
            total_visits = s.total_visits;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(total_visits, 6);

    let dev_visits: DeviceVisitsResponse = http
        .get(format!("{}/api/devices/esp8266-001/visits", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dev_visits.session_visits, 6);

    // 5. Verify enriched diagnostics snapshot
    let diag: DiagnosticsSnapshot = http
        .get(format!("{}/api/devices/esp8266-001/diagnostics", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(diag.current.cpu_freq_mhz, Some(160));
    assert_eq!(diag.current.runtime_mode.as_deref(), Some("sdk"));
    assert_eq!(diag.current.heap_source.as_deref(), Some("sdk-dram"));
    assert_eq!(diag.current.free_heap, Some(35840));
    assert_eq!(diag.current.min_free_heap, Some(31744));
    assert_eq!(diag.current.kernel_heap_total, Some(1024));
    assert_eq!(diag.health.status, "HEALTHY");

    let wifi: WifiProbeSnapshot = http
        .get(format!("{}/api/wifi/esp8266-001", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wifi.connected_ssid.as_deref(), Some("HomeWiFi"));
    assert_eq!(wifi.aps.len(), 1);

    // 6. Downlink LED SOS + DIAG_SYNC refresh verified on the real MQTT subscription
    let cmd_rec: CommandRecord = http
        .post(format!("{}/api/devices/esp8266-001/led", base))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "action": "SOS" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cmd_rec.status, "PENDING");

    let received_led = tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received_led["commandId"], cmd_rec.command_id);
    assert_eq!(received_led["action"], "SOS");

    mqtt_client
        .publish(
            "iot/devices/esp8266-001/ack",
            QoS::AtMostOnce,
            false,
            format!(
                r#"{{"deviceId":"esp8266-001","commandId":"{}","type":"LED","success":true,"ledState":"SOS","message":"LED effect updated"}}"#,
                cmd_rec.command_id
            ),
        )
        .await
        .unwrap();

    let diag_cmd: CommandRecord = http
        .post(format!(
            "{}/api/devices/esp8266-001/diagnostics/refresh",
            base
        ))
        .header("X-CSRF-Token", &csrf)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(diag_cmd.cmd_type, "DIAG_SYNC");
    let received_diag = tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received_diag["type"], "DIAG_SYNC");

    // 7. OTA Container Checks:
    // (a) Corrupt GNSE CRC-32 rejected with 400
    let bad_gnse = build_gienah_container(b"GNSE", 0x1020, true);
    let bad_form = Form::new()
        .text("version", "2.1.0-gienah")
        .part("file", Part::bytes(bad_gnse).file_name("bad.bin"));
    let bad_resp = http
        .post(format!("{}/api/ota/firmware", base))
        .header("X-CSRF-Token", &csrf)
        .multipart(bad_form)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    // (b) Bare-metal GNBE rejected when pushed to SDK-mode device
    let gnbe_bin = build_gienah_container(b"GNBE", 0x1020, false);
    let gnbe_fw: FirmwareSummary = http
        .post(format!("{}/api/ota/firmware", base))
        .header("X-CSRF-Token", &csrf)
        .multipart(
            Form::new()
                .text("version", "2.1.0-rtos")
                .part("file", Part::bytes(gnbe_bin).file_name("rtos.bin")),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gnbe_fw.container_format, "GNBE");

    let mismatch_resp = http
        .post(format!("{}/api/ota/devices/esp8266-001/upgrade", base))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "firmwareId": gnbe_fw.id }))
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch_resp.status(), StatusCode::BAD_REQUEST);

    // (c) Valid GNSE container uploads, dispatches over MQTT, serves x-MD5 binary, and verifies post-reboot!
    let gnse_bin = build_gienah_container(b"GNSE", 0x1020, false);
    let gnse_fw: FirmwareSummary = http
        .post(format!("{}/api/ota/firmware", base))
        .header("X-CSRF-Token", &csrf)
        .multipart(Form::new().text("version", "2.1.0-gienah").part(
            "file",
            Part::bytes(gnse_bin.clone()).file_name("sdk_update.bin"),
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gnse_fw.container_format, "GNSE");

    let ota_job: OtaJobView = http
        .post(format!("{}/api/ota/devices/esp8266-001/upgrade", base))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({
            "firmwareId": gnse_fw.id,
            "downloadHost": "127.0.0.1"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ota_job.status, "DISPATCHED");

    let received_ota = tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received_ota["type"], "OTA");
    let dl_url = received_ota["url"].as_str().unwrap();

    // Unauthenticated MCU HTTP client downloads OTA image using one-time job token
    let mcu_http = Client::new();
    let dl_resp = mcu_http.get(dl_url).send().await.unwrap();
    assert_eq!(dl_resp.status(), StatusCode::OK);
    assert!(dl_resp.headers().get("x-MD5").is_some());
    assert_eq!(dl_resp.bytes().await.unwrap().as_ref(), gnse_bin.as_slice());

    // Device reports REBOOT_PENDING -> server transitions to VERIFYING (95%)
    mqtt_client
        .publish(
            "iot/devices/esp8266-001/ota/progress",
            QoS::AtMostOnce,
            false,
            format!(
                r#"{{"deviceId":"esp8266-001","commandId":"{}","status":"REBOOT_PENDING","progress":100,"message":"Staged"}}"#,
                ota_job.command_id
            ),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    let jobs: Vec<OtaJobView> = http
        .get(format!("{}/api/ota/jobs?deviceId=esp8266-001", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(jobs[0].status, "VERIFYING");

    // Device reports new version 2.1.0-gienah -> server marks SUCCESS (100%)
    mqtt_client
        .publish(
            "iot/devices/esp8266-001/status",
            QoS::AtMostOnce,
            true,
            r#"{"deviceId":"esp8266-001","online":true,"bootId":"boot-rust-2","targetModel":"NodeMCU-ESP8266-12E","firmwareVersion":"2.1.0-gienah","firmwareTag":"GIENAH-RUST-IOT","buildTime":"2026-12-25 Rust/GienahOS","runtimeMode":"sdk","cpuFreqMHz":160,"freeHeap":36200,"ledState":"OFF","freeSketchSpace":983040,"rssi":-49}"#,
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    let verified_jobs: Vec<OtaJobView> = http
        .get(format!("{}/api/ota/jobs?deviceId=esp8266-001", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(verified_jobs[0].status, "SUCCESS");
    assert_eq!(verified_jobs[0].progress, 100);

    let _ = mqtt_client.disconnect().await;
    pump.abort();
    server.shutdown().await;
}
