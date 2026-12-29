//! All transport is loopback: real MQTT broker, authenticated HTTP, SQLite.
//! Hardware and serial protocol execution are covered by the paired QEMU test.
use gienah_iot_server::{config::ServerConfig, start_server, RunningServer};
use reqwest::{Client, StatusCode};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};

const DEVICE: &str = "esp8266-001";
const ROOT: &str = "iot/devices/esp8266-001";

struct TestMqtt {
    client: AsyncClient,
    commands: mpsc::UnboundedReceiver<rumqttc::Publish>,
    pump: JoinHandle<()>,
}

impl TestMqtt {
    async fn connect(server: &RunningServer, id: &str) -> Self {
        let mut opts = MqttOptions::new(
            id,
            server.mqtt_addr.ip().to_string(),
            server.mqtt_addr.port(),
        );
        opts.set_keep_alive(Duration::from_secs(10));
        let (client, mut eventloop) = AsyncClient::new(opts, 32);
        let (tx, commands) = mpsc::unbounded_channel();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let pump = tokio::spawn(async move {
            let mut ready = Some(ready_tx);
            while let Ok(event) = eventloop.poll().await {
                match event {
                    Event::Incoming(Packet::SubAck(_)) => {
                        if let Some(tx) = ready.take() {
                            let _ = tx.send(());
                        }
                    }
                    Event::Incoming(Packet::Publish(p)) => {
                        let _ = tx.send(p);
                    }
                    _ => {}
                }
            }
        });
        client
            .subscribe(format!("{ROOT}/commands"), QoS::AtMostOnce)
            .await
            .unwrap();
        timeout(Duration::from_secs(2), ready_rx)
            .await
            .unwrap()
            .unwrap();
        Self {
            client,
            commands,
            pump,
        }
    }

    async fn send(&self, suffix: &str, body: Value, retain: bool) {
        self.client
            .publish(
                format!("{ROOT}/{suffix}"),
                QoS::AtLeastOnce,
                retain,
                body.to_string(),
            )
            .await
            .unwrap();
    }

    async fn next(&mut self) -> Value {
        let p = timeout(Duration::from_secs(2), self.commands.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!p.retain);
        serde_json::from_slice(&p.payload).unwrap()
    }

    async fn no_command(&mut self) {
        assert!(!matches!(
            timeout(Duration::from_millis(150), self.commands.recv()).await,
            Ok(Some(_))
        ));
    }
}

impl Drop for TestMqtt {
    fn drop(&mut self) {
        self.pump.abort();
    }
}

fn telemetry(boot: u32, panel: u32, session: u32, tick: u32, brightness: Option<u8>) -> Value {
    json!({
        "deviceId":DEVICE,"gatewayBoot":boot,"panelBoot":panel,"session":session,"gatewayTick":tick,
        "online":brightness.is_some(),"sampleAgeMs":brightness.map(|_|12),
        "sample":brightness.map(|b|json!({
            "brightness":b,"lightPct":71,"watchdog":true,"tasks":7,"tickMs":tick+1700,
            "heapUsed":5136,"heapTotal":16384,"mcuCentiC":3013,"mpuCentiC":3753,
            "accelMg":[500,-250,1000],"gyroMdps":[10000,-5000,2500],
            "mode":4,"lights":129,"buzzer":false,"knob":false,
        }))
    })
}

fn metrics() -> Value {
    json!({
        "deviceId":DEVICE,"gatewayBoot":42,"panelBoot":76,"session":3,"gatewayTick":700,
        "rxFrames":13,"txFrames":12,"rxBytes":800,"txBytes":300,"crcErrors":1,
        "formatErrors":0,"rxOverflow":0,"rxHighWater":23,"retries":1,"timeouts":0,
        "stale":0,"disconnects":0,"rttMs":13,"rttMaxMs":15,"logDrops":0,
        "panel":{"rxFrames":12,"txFrames":13,"crcErrors":0,"formatErrors":0,
            "rxOverflow":0,"duplicates":0,"applied":1,"stale":0},
    })
}

fn event(id: u32) -> Value {
    json!({
        "deviceId":DEVICE,"gatewayBoot":42,"panelBoot":76,"session":3,"gatewayTick":701,
        "eventId":id,"source":"gateway","direction":"rx","kind":"CRC","level":"WARN",
        "seq":6,"value":null,"commandId":null,
    })
}

fn ack(cmd: &Value, status: &str, value: Option<u8>, seq: u16) -> Value {
    json!({
        "deviceId":DEVICE,"commandId":cmd["commandId"],"type":"PANEL_BRIGHTNESS",
        "gatewayBoot":cmd["gatewayBoot"],"panelBoot":cmd["panelBoot"],"session":cmd["session"],
        "seq":seq,"status":status,"success":status=="APPLIED","value":value,"message":"Panel result",
    })
}

async fn login(http: &Client, base: &str) -> String {
    let login: Value = http
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username":"admin","password":"123456"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = login["csrfToken"].as_str().unwrap().to_string();
    let changed = http.post(format!("{base}/api/auth/password"))
        .header("X-CSRF-Token",&token)
        .json(&json!({"oldPassword":"123456","newPassword":"PairedIntegration2026","confirmPassword":"PairedIntegration2026"}))
        .send().await.unwrap();
    assert_eq!(changed.status(), StatusCode::OK);
    token
}

async fn get(http: &Client, path: &str) -> Value {
    http.get(path)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn until(http: &Client, path: &str, test: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..80 {
        let v = get(http, path).await;
        if test(&v) {
            return v;
        }
        sleep(Duration::from_millis(25)).await;
    }
    panic!(
        "Timed out waiting for {path}, got {}",
        get(http, path).await
    )
}

#[tokio::test]
async fn paired_commands_and_telemetry_over_real_mqtt_http() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("paired.sqlite");
    let mut config = ServerConfig::for_test();
    config.panel_store_path = Some(database.clone());
    let server = start_server(config).await.unwrap();
    let base = format!("http://{}", server.http_addr);
    let path = format!("{base}/api/devices/{DEVICE}");
    let panel = format!("{path}/panel");
    let control = format!("{path}/panel/brightness");
    let commands = format!("{path}/panel/commands");
    let http = Client::builder()
        .cookie_store(true)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let unauth = http.get(&panel).send().await.unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let token = login(&http, &base).await;
    let no_csrf = http
        .post(&control)
        .json(&json!({"value":60}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
    let mut gateway = TestMqtt::connect(&server, "esp8266-001-0000002a").await;
    let mut rogue = TestMqtt::connect(&server, "esp8266-002-0000002a").await;
    let mut observer = TestMqtt::connect(&server, "diagnostic-observer").await;

    // Paired gateway control policy becomes active at birth, before its
    // STM32 produces any sample. It cannot downgrade during this connection.
    gateway
        .send(
            "status",
            json!({"deviceId":DEVICE,"online":true,"panelLink":true}),
            true,
        )
        .await;
    gateway
        .send(
            "status",
            json!({"deviceId":DEVICE,"online":true,"panelLink":false}),
            true,
        )
        .await;
    observer.send("commands",json!({"commandId":"unsafe-ota","type":"OTA","version":"x","url":"http://127.0.0.1/file","size":10}),false).await;
    observer
        .send(
            "commands",
            json!({"commandId":"unsafe-reboot","type":"REBOOT"}),
            false,
        )
        .await;
    gateway.no_command().await;
    // Retained, cross-device and stale/invalid samples may not enable controls.
    rogue
        .send(
            "panel/telemetry",
            telemetry(42, 76, 3, 200, Some(81)),
            false,
        )
        .await;
    gateway
        .send("panel/telemetry", telemetry(42, 76, 3, 200, Some(81)), true)
        .await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(get(&http, &panel).await["supported"], false);
    gateway
        .send(
            "panel/telemetry",
            telemetry(42, 76, 3, 500, Some(42)),
            false,
        )
        .await;
    let snap = until(&http, &panel, |v| v["online"] == true).await;
    assert_eq!(snap["sample"]["brightness"], 42);
    assert_eq!(snap["gatewayBoot"], 42);
    assert!(snap["sampleAgeMs"].as_u64().unwrap() >= 12);

    // Actual MQTT data updates HTTP snapshots and sends the existing SSE kind.
    let mut sse = http
        .get(format!("{base}/api/events/stream"))
        .send()
        .await
        .unwrap();
    gateway.send("link/metrics", metrics(), false).await;
    let update = timeout(Duration::from_secs(2), async {
        let mut text = String::new();
        loop {
            let chunk = sse.chunk().await.unwrap().expect("open SSE");
            text.push_str(&String::from_utf8_lossy(&chunk));
            if text.contains("\"kind\":\"link\"") {
                break text;
            }
        }
    })
    .await
    .unwrap();
    assert!(update.contains(DEVICE));
    drop(sse);
    let link = until(&http, &format!("{path}/link"), |v| {
        v["metrics"]["crcErrors"] == 1
    })
    .await;
    assert_eq!(link["metrics"]["panel"]["applied"], 1);
    gateway.send("link/events", event(7), false).await;
    gateway.send("link/events", event(7), false).await;
    gateway.send("link/events", event(8), false).await;
    let events =
        format!("{path}/link/events?source=gateway&level=WARN&kind=CRC&direction=rx&limit=1");
    let page = until(&http, &events, |v| v["nextBefore"].is_number()).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["eventId"], 8);
    let older = get(&http, &format!("{events}&before={}", page["nextBefore"])).await;
    assert_eq!(older["items"].as_array().unwrap().len(), 1);
    assert_eq!(older["items"][0]["eventId"], 7);
    assert!(older["nextBefore"].is_null());
    let invalid = http
        .post(&control)
        .header("X-CSRF-Token", &token)
        .json(&json!({"value":101}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    // Optional omission stays supported, but a present expectedIdentity
    // must be a complete strict object of unsigned integers.
    for invalid_identity in [
        json!(null),
        json!({"gatewayBoot":42,"panelBoot":76}),
        json!({"gatewayBoot":42,"panelBoot":76,"session":3,"extra":0}),
        json!({"gatewayBoot":42,"panelBoot":76,"session":"3"}),
        json!({"gatewayBoot":42,"panelBoot":76,"session":3.5}),
        json!({"gatewayBoot":42,"panelBoot":76,"session":-1}),
        json!({"gatewayBoot":42,"panelBoot":76,"session":4294967296_u64}),
        json!([42, 76, 3]),
    ] {
        let invalid = http
            .post(&control)
            .header("X-CSRF-Token", &token)
            .json(&json!({"value":57,"expectedIdentity":invalid_identity}))
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    let duplicate = http.post(&control).header("X-CSRF-Token",&token)
        .header("Content-Type","application/json")
        .body(r#"{"value":57,"expectedIdentity":{"gatewayBoot":42,"gatewayBoot":43,"panelBoot":76,"session":3}}"#)
        .send().await.unwrap();
    assert_eq!(duplicate.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let stale_page = http
        .post(&control)
        .header("X-CSRF-Token", &token)
        .json(&json!({"value":57,"expectedIdentity":{"gatewayBoot":42,"panelBoot":76,"session":2}}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_page.status(), StatusCode::CONFLICT);
    assert!(stale_page.json::<Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("刷新"));
    assert!(get(&http, &commands).await["items"]
        .as_array()
        .unwrap()
        .is_empty());
    // Only protected HTTP can originate a paired control, unicast to gateway.
    rogue
        .send(
            "commands",
            json!({"commandId":"unsafe-led","type":"LED","action":"OFF"}),
            false,
        )
        .await;
    rogue
        .send(
            "commands",
            json!({"type":"PANEL_BRIGHTNESS","value":77}),
            true,
        )
        .await;
    gateway.no_command().await;
    let request = http
        .post(&control)
        .header("X-CSRF-Token", &token)
        .json(&json!({"value":57,"expectedIdentity":{"gatewayBoot":42,"panelBoot":76,"session":3}}))
        .send()
        .await
        .unwrap();
    assert_eq!(request.status(), StatusCode::ACCEPTED);
    let requested: Value = request.json().await.unwrap();
    let wire = gateway.next().await;
    assert_eq!(wire["commandId"], requested["commandId"]);
    assert_eq!(wire["value"], 57);
    assert_eq!(wire["gatewayTick"], 500);
    rogue.no_command().await;
    observer.no_command().await;

    let busy = http
        .post(&control)
        .header("X-CSRF-Token", &token)
        .json(&json!({"value":59}))
        .send()
        .await
        .unwrap();
    assert_eq!(busy.status(), StatusCode::CONFLICT);
    rogue
        .send("ack", ack(&wire, "APPLIED", Some(57), 9), false)
        .await;
    gateway
        .send("ack", ack(&wire, "APPLIED", Some(57), 9), true)
        .await;
    let mut wrong_session = ack(&wire, "APPLIED", Some(57), 9);
    wrong_session["session"] = json!(2);
    gateway.send("ack", wrong_session, false).await;
    gateway
        .send("ack", ack(&wire, "APPLIED", Some(56), 9), false)
        .await;
    sleep(Duration::from_millis(150)).await;
    assert_eq!(get(&http, &panel).await["lastCommand"]["status"], "PENDING");

    gateway
        .send("ack", ack(&wire, "SENT", None, 9), false)
        .await;
    until(&http, &panel, |v| v["lastCommand"]["status"] == "SENT").await;
    gateway
        .send("ack", ack(&wire, "APPLIED", Some(57), 10), false)
        .await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(get(&http, &panel).await["lastCommand"]["status"], "SENT");
    gateway
        .send("ack", ack(&wire, "APPLIED", Some(57), 9), false)
        .await;
    let applied = until(&http, &panel, |v| v["lastCommand"]["status"] == "APPLIED").await;
    assert_eq!(applied["lastCommand"]["actualValue"], 57);
    gateway
        .send("ack", ack(&wire, "SENT", None, 9), false)
        .await;
    gateway
        .send(
            "panel/telemetry",
            telemetry(42, 76, 3, 1500, Some(57)),
            false,
        )
        .await;
    until(&http, &panel, |v| v["sample"]["brightness"] == 57).await;
    assert_eq!(get(&http, &panel).await["lastCommand"]["status"], "APPLIED");

    // A reconnection with new UART session invalidates pending controls.
    let req = http
        .post(&control)
        .header("X-CSRF-Token", &token)
        .json(&json!({"value":65}))
        .send()
        .await
        .unwrap();
    assert_eq!(req.status(), StatusCode::ACCEPTED);
    let pending = gateway.next().await;
    gateway
        .send("panel/telemetry", telemetry(42, 76, 3, 1700, None), false)
        .await;
    let stale = until(&http, &panel, |v| v["online"] == false).await;
    assert_eq!(stale["sample"]["brightness"], 57);
    assert_eq!(stale["stale"], true);
    assert_eq!(stale["lastCommand"]["status"], "UNKNOWN");
    gateway
        .send("ack", ack(&pending, "APPLIED", Some(65), 11), false)
        .await;
    gateway
        .send(
            "panel/telemetry",
            telemetry(42, 76, 4, 1900, Some(57)),
            false,
        )
        .await;
    until(&http, &panel, |v| v["session"] == 4).await;
    let command_count = get(&http, &commands).await["items"]
        .as_array()
        .unwrap()
        .len();
    let stale_page = http
        .post(&control)
        .header("X-CSRF-Token", &token)
        .json(&json!({"value":66,"expectedIdentity":{"gatewayBoot":42,"panelBoot":76,"session":3}}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_page.status(), StatusCode::CONFLICT);
    assert!(stale_page.json::<Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("面板会话已变化"));
    assert_eq!(
        get(&http, &commands).await["items"]
            .as_array()
            .unwrap()
            .len(),
        command_count
    );
    gateway.no_command().await;
    gateway
        .send(
            "panel/telemetry",
            telemetry(42, 76, 3, 2000, Some(99)),
            false,
        )
        .await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(get(&http, &panel).await["sample"]["brightness"], 57);

    // STM32 backup-domain loss may reuse an old panel boot ID. The
    // negotiated epoch remains strictly increasing on one gateway boot.
    gateway
        .send(
            "panel/telemetry",
            telemetry(42, 77, 5, 2200, Some(58)),
            false,
        )
        .await;
    until(&http, &panel, |v| v["panelBoot"] == 77 && v["session"] == 5).await;
    gateway
        .send(
            "panel/telemetry",
            telemetry(42, 76, 6, 2300, Some(57)),
            false,
        )
        .await;
    until(&http, &panel, |v| v["panelBoot"] == 76 && v["session"] == 6).await;
    for bad in [
        telemetry(42, 76, 4, 2400, Some(99)),
        telemetry(42, 77, 5, 2450, Some(98)),
        telemetry(42, 77, 6, 2500, Some(97)),
        telemetry(42, 76, 4, 2550, None),
        telemetry(42, 0, 0, 2600, None),
    ] {
        gateway.send("panel/telemetry", bad, false).await;
    }
    sleep(Duration::from_millis(100)).await;
    let current = get(&http, &panel).await;
    assert_eq!(current["gatewayTick"], 2300);
    assert_eq!(current["session"], 6);
    assert_eq!(current["sample"]["brightness"], 57);
    assert_eq!(current["online"], true);

    // Delayed metrics cannot override the confirmed UART epoch, even with
    // a larger gateway tick. Current metrics can still become fresh.
    let mut old_metrics = metrics();
    old_metrics["session"] = json!(5);
    old_metrics["panelBoot"] = json!(77);
    old_metrics["gatewayTick"] = json!(9999);
    gateway.send("link/metrics", old_metrics, false).await;
    let mut new_metrics = metrics();
    new_metrics["session"] = json!(6);
    new_metrics["gatewayTick"] = json!(2310);
    gateway.send("link/metrics", new_metrics, false).await;
    let current_link = until(&http, &format!("{path}/link"), |v| {
        v["metrics"]["session"] == 6
    })
    .await;
    assert_eq!(current_link["metrics"]["panelBoot"], 76);

    // MQTT reconnect does not reset UART epoch and tick fences. New samples
    // on the existing UART session enable control, old reports do not.
    gateway = TestMqtt::connect(&server, "esp8266-001-0000002a").await;
    until(&http, &panel, |v| {
        v["online"] == false && v["gatewayBoot"] == 42
    })
    .await;
    gateway
        .send(
            "panel/telemetry",
            telemetry(42, 76, 6, 2300, Some(57)),
            false,
        )
        .await;
    gateway
        .send(
            "panel/telemetry",
            telemetry(42, 77, 5, 4000, Some(99)),
            false,
        )
        .await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(get(&http, &panel).await["online"], false);
    gateway
        .send(
            "panel/telemetry",
            telemetry(42, 76, 6, 2400, Some(57)),
            false,
        )
        .await;
    until(&http, &panel, |v| {
        v["online"] == true && v["gatewayTick"] == 2400
    })
    .await;

    let minute = get(&http, &format!("{path}/panel/history/minute?limit=120")).await;
    let minute_items = minute["items"].as_array().unwrap();
    assert!(minute_items.iter().any(|m| m["gatewayBoot"] == 42
        && m["session"] == 6
        && m["panelBoot"] == 76
        && m["brightness"]["avg"] == 57.0
        && m["sampleCount"].as_u64().unwrap() > 0));
    assert!(minute_items
        .iter()
        .any(|m| m["gatewayBoot"] == 42 && m["session"] == 5 && m["panelBoot"] == 77));

    // Old MQTT connection cannot publish after a newer gateway boot.
    let mut new_gateway = TestMqtt::connect(&server, "esp8266-001-0000002b").await;
    new_gateway
        .send(
            "panel/telemetry",
            telemetry(43, 76, 1, 200, Some(57)),
            false,
        )
        .await;
    until(&http, &panel, |v| {
        v["gatewayBoot"] == 43 && v["online"] == true
    })
    .await;
    gateway
        .send(
            "panel/telemetry",
            telemetry(42, 76, 4, 2500, Some(99)),
            false,
        )
        .await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(get(&http, &panel).await["sample"]["brightness"], 57);
    let req = http
        .post(&control)
        .header("X-CSRF-Token", &token)
        .json(&json!({"value":71}))
        .send()
        .await
        .unwrap();
    assert_eq!(req.status(), StatusCode::ACCEPTED);
    let pending = new_gateway.next().await;
    gateway.no_command().await;

    // With continuing telemetry a lost ACK expires independently of UART liveness.
    for i in 1..=7 {
        sleep(Duration::from_millis(900)).await;
        new_gateway
            .send(
                "panel/telemetry",
                telemetry(43, 76, 1, 200 + i * 900, Some(57)),
                false,
            )
            .await;
    }
    let expired = until(&http, &panel, |v| v["lastCommand"]["status"] == "UNKNOWN").await;
    assert_eq!(expired["online"], true);
    new_gateway
        .send("ack", ack(&pending, "APPLIED", Some(71), 1), false)
        .await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(get(&http, &panel).await["lastCommand"]["status"], "UNKNOWN");

    // Silent UART while MQTT remains alive invalidates sample and locks control.
    sleep(Duration::from_millis(4300)).await;
    let stale = until(&http, &panel, |v| v["stale"] == true).await;
    assert_eq!(stale["gatewayOnline"], true);
    let rejected = http
        .post(&control)
        .header("X-CSRF-Token", &token)
        .json(&json!({"value":70}))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::CONFLICT);
    let history = get(&http, &format!("{path}/panel/history?limit=5")).await;
    assert_eq!(history["items"][0]["online"], false);
    assert!(history["items"][0]["sample"].is_null());
    let persisted_commands = get(&http, &commands).await;
    assert_eq!(persisted_commands["items"].as_array().unwrap().len(), 3);

    // Persistence retains history after server restart and marks no gateway online.
    drop(observer);
    drop(rogue);
    drop(gateway);
    drop(new_gateway);
    server.shutdown().await;
    let mut cfg = ServerConfig::for_test();
    cfg.panel_store_path = Some(database);
    let server = start_server(cfg).await.unwrap();
    let restart_http = Client::builder().cookie_store(true).build().unwrap();
    let restart_base = format!("http://{}", server.http_addr);
    login(&restart_http, &restart_base).await;
    let presence = get(
        &restart_http,
        &format!("{restart_base}/api/devices/presence"),
    )
    .await;
    assert_eq!(presence[0]["deviceId"], DEVICE);
    assert_eq!(presence[0]["online"], false);
    let persisted_status = get(
        &restart_http,
        &format!("{restart_base}/api/devices/{DEVICE}/status"),
    )
    .await;
    assert_eq!(persisted_status["online"], false);
    let snapshot = server.state.panel.snapshot(DEVICE).unwrap();
    assert!(!snapshot.online && !snapshot.gateway_online && snapshot.stale);
    assert_eq!(snapshot.sample.unwrap().brightness, 57);
    assert_eq!(
        server
            .state
            .panel
            .commands(DEVICE, &Default::default())
            .unwrap()
            .items
            .len(),
        3
    );
    assert!(
        server
            .state
            .panel
            .events(DEVICE, &Default::default())
            .unwrap()
            .items
            .len()
            > 3
    );
    let minute = get(
        &restart_http,
        &format!("{restart_base}/api/devices/{DEVICE}/panel/history/minute"),
    )
    .await;
    assert!(!minute["items"].as_array().unwrap().is_empty());
    server.shutdown().await;
}
