//! Product MQTT policy. Transport, framing, subscription, reconnect and
//! send deadlines belong to gienah-service::mqtt_client.

use super::commands::process_mqtt_command;
#[cfg(feature = "ota")]
use super::topics::TOPIC_OTA_PROGRESS;
use super::{
    telemetry,
    topics::{
        MQTT_RETRY_MS, MQTT_SYNC_MS, TOPIC_ACK, TOPIC_COMMANDS, TOPIC_DIAGNOSTICS, TOPIC_EVENTS,
        TOPIC_STATUS, TOPIC_VISITS, TOPIC_WIFI_SCAN,
    },
};
use crate::{config::DEVICE_ID, poll_scan, with_iot_state};
use core::fmt::Write;
use gienah_hal::{HalError, WifiStationStatus};
use gienah_os_core::{cell::SyncCell, device, kinfo, kwarn};
use gienah_service::mqtt_client::{
    Application, ClientBuffers, ConnectionOptions, DeviceTransport, MqttClient, PacketWriter,
};
#[cfg(feature = "ota")]
use gienah_service::ota::OtaStepEvent;
use gienah_service::{json::FixedStr, mqtt::MqttWill};

struct ProductBuffers {
    payload: FixedStr<{ telemetry::PAYLOAD_BYTES }>,
    ack: FixedStr<320>,
    event: FixedStr<320>,
}
struct Buffers {
    client: ClientBuffers,
    product: ProductBuffers,
}
static BUFFERS: SyncCell<Buffers> = SyncCell::new(Buffers {
    client: ClientBuffers::new(),
    product: ProductBuffers {
        payload: FixedStr::new(),
        ack: FixedStr::new(),
        event: FixedStr::new(),
    },
});

#[cfg(feature = "ota")]
struct OtaReport {
    command_id: FixedStr<40>,
    status: &'static str,
    progress: i32,
    message: FixedStr<96>,
}

const CMD_ACK: u8 = 1;
const CMD_STATUS: u8 = 2;
const CMD_EVENT: u8 = 4;
const CMD_DIAG: u8 = 8;
const SYNC_VISIT: u8 = 1;
const SYNC_DIAG: u8 = 2;
const BIRTH_STATUS: u8 = 1;
const BIRTH_DIAG: u8 = 2;
const BIRTH_VISIT: u8 = 4;
const BIRTH_EVENT: u8 = 8;

struct ProductSession {
    #[cfg(feature = "panel-link")]
    panel: crate::panel::mqtt::Publisher,
    birth: u8,
    command_reply: u8,
    sync: u8,
    scan_ready: bool,
    #[cfg(feature = "ota")]
    ota_report: Option<OtaReport>,
    last_sync_ms: u32,
    pending_reboot: Option<u32>,
    reboot_after_reply: bool,
}

impl ProductSession {
    const fn new() -> Self {
        Self {
            #[cfg(feature = "panel-link")]
            panel: crate::panel::mqtt::Publisher::new(),
            birth: 0,
            command_reply: 0,
            sync: 0,
            scan_ready: false,
            #[cfg(feature = "ota")]
            ota_report: None,
            last_sync_ms: 0,
            pending_reboot: None,
            reboot_after_reply: false,
        }
    }

    fn next_output(
        &mut self,
        now: u32,
        boot_id: &str,
        rssi: i8,
        buf: &mut ProductBuffers,
        writer: &mut PacketWriter<'_>,
    ) -> Result<(), HalError> {
        if self.command_reply & CMD_ACK != 0 {
            writer.publish(TOPIC_ACK, buf.ack.as_bytes(), false)?;
            self.command_reply &= !CMD_ACK;
            return Ok(());
        }
        // The scan payload currently owns the shared formatting scratch; send
        // it before generating any other message that uses that scratch.
        if self.scan_ready {
            writer.publish(TOPIC_WIFI_SCAN, buf.payload.as_bytes(), false)?;
            self.scan_ready = false;
            return Ok(());
        }
        let p = &mut buf.payload;
        if self.command_reply & CMD_STATUS != 0 {
            p.clear();
            let led = with_iot_state(|st| st.led.state_name());
            telemetry::build_device_status_json(p, true, boot_id, led, rssi);
            writer.publish(TOPIC_STATUS, p.as_bytes(), true)?;
            self.command_reply &= !CMD_STATUS;
            return Ok(());
        }
        if self.command_reply & CMD_EVENT != 0 {
            writer.publish(TOPIC_EVENTS, buf.event.as_bytes(), false)?;
            self.command_reply &= !CMD_EVENT;
            return Ok(());
        }
        if self.command_reply & CMD_DIAG != 0 {
            p.clear();
            let led = with_iot_state(|st| st.led.state_name());
            telemetry::build_diagnostics_json(p, boot_id, led, rssi);
            writer.publish(TOPIC_DIAGNOSTICS, p.as_bytes(), false)?;
            self.command_reply &= !CMD_DIAG;
            return Ok(());
        }
        if self.birth != 0 {
            let flag = 1u8 << self.birth.trailing_zeros();
            self.birth &= !flag;
            p.clear();
            let (topic, retain) = match flag {
                BIRTH_STATUS => {
                    let led = with_iot_state(|st| {
                        st.pending_status_publish = false;
                        st.led.state_name()
                    });
                    telemetry::build_device_status_json(p, true, boot_id, led, rssi);
                    (TOPIC_STATUS, true)
                }
                BIRTH_DIAG => {
                    let led = with_iot_state(|st| st.led.state_name());
                    telemetry::build_diagnostics_json(p, boot_id, led, rssi);
                    (TOPIC_DIAGNOSTICS, false)
                }
                BIRTH_VISIT => {
                    let visits = with_iot_state(|st| {
                        st.pending_visit_publish = false;
                        st.page_visits
                    });
                    telemetry::build_visit_json(p, boot_id, visits, "/sync");
                    (TOPIC_VISITS, false)
                }
                _ => {
                    telemetry::build_event_json(p, "INFO", "MQTT", "Connected to broker");
                    (TOPIC_EVENTS, false)
                }
            };
            writer.publish(topic, p.as_bytes(), retain)?;
            return Ok(());
        }
        #[cfg(feature = "ota")]
        if let Some(report) = self.ota_report.take() {
            p.clear();
            telemetry::build_ota_progress_json(
                p,
                report.command_id.as_str(),
                report.status,
                report.progress,
                report.message.as_str(),
            );
            writer.publish(TOPIC_OTA_PROGRESS, p.as_bytes(), false)?;
            return Ok(());
        }

        let (visit, status, visits, led, ota_busy) = with_iot_state(|st| {
            let visit = st.pending_visit_publish;
            // Consume only the flag being serialized while the same lock is
            // held. A concurrent RTOS web visit must leave a new pending flag.
            let status = !visit && st.pending_status_publish;
            if visit {
                st.pending_visit_publish = false;
            }
            if status {
                st.pending_status_publish = false;
            }
            (
                visit,
                status,
                st.page_visits,
                st.led.state_name(),
                st.ota_busy(),
            )
        });
        if visit {
            p.clear();
            telemetry::build_visit_json(p, boot_id, visits, "/");
            writer.publish(TOPIC_VISITS, p.as_bytes(), false)?;
            self.last_sync_ms = now;
            return Ok(());
        }
        if status {
            p.clear();
            telemetry::build_device_status_json(p, true, boot_id, led, rssi);
            writer.publish(TOPIC_STATUS, p.as_bytes(), true)?;
            return Ok(());
        }
        if !ota_busy && now.wrapping_sub(self.last_sync_ms) >= MQTT_SYNC_MS {
            self.last_sync_ms = now;
            self.sync |= SYNC_VISIT | SYNC_DIAG;
        }
        if self.sync & SYNC_VISIT != 0 {
            p.clear();
            telemetry::build_visit_json(p, boot_id, visits, "/sync");
            writer.publish(TOPIC_VISITS, p.as_bytes(), false)?;
            self.sync &= !SYNC_VISIT;
            return Ok(());
        }
        if self.sync & SYNC_DIAG != 0 {
            p.clear();
            telemetry::build_diagnostics_json(p, boot_id, led, rssi);
            writer.publish(TOPIC_DIAGNOSTICS, p.as_bytes(), false)?;
            self.sync &= !SYNC_DIAG;
            return Ok(());
        }
        #[cfg(feature = "panel-link")]
        self.panel.publish(now, p, writer)?;
        Ok(())
    }
}

struct ProductCallbacks<'a> {
    state: &'a mut ProductSession,
    buffers: &'a mut ProductBuffers,
    boot_id: &'a str,
    rssi: i8,
}

impl Application for ProductCallbacks<'_> {
    fn connected(&mut self, now: u32) {
        self.state.birth = BIRTH_STATUS | BIRTH_DIAG | BIRTH_VISIT | BIRTH_EVENT;
        self.state.last_sync_ms = now;
        with_iot_state(|st| st.mqtt_connected = true);
        kinfo!("[MQTT] Connected to broker & subscribed {}", TOPIC_COMMANDS);
    }

    fn disconnected(&mut self) {
        #[cfg(feature = "panel-link")]
        {
            self.state.panel = crate::panel::mqtt::Publisher::new();
        }
        self.state.birth = 0;
        self.state.command_reply = 0;
        self.state.sync = 0;
        self.state.scan_ready = false;
        #[cfg(feature = "ota")]
        {
            self.state.ota_report = None;
        }
        self.state.reboot_after_reply = false;
        with_iot_state(|st| st.mqtt_connected = false);
    }

    fn can_receive(&self) -> bool {
        self.state.command_reply == 0 && self.state.birth == 0
    }

    fn allow_retained(&self) -> bool {
        false
    }

    fn received(&mut self, now: u32, topic: &str, payload: &[u8]) {
        if let Some(flags) = process_mqtt_command(
            topic,
            payload,
            now,
            &mut self.buffers.ack,
            &mut self.buffers.event,
        ) {
            self.state.command_reply = CMD_ACK
                | if flags.publish_status { CMD_STATUS } else { 0 }
                | if flags.has_event { CMD_EVENT } else { 0 }
                | if flags.publish_diagnostics {
                    CMD_DIAG
                } else {
                    0
                };
            if flags.reboot_after {
                // Try to deliver ACK and event first, but a stalled peer
                // cannot suppress an accepted command forever.
                self.state.reboot_after_reply = true;
                self.state.pending_reboot = Some(now.wrapping_add(2_000));
            }
        }
    }

    fn next_publish(&mut self, now: u32, writer: &mut PacketWriter<'_>) -> Result<(), HalError> {
        self.state
            .next_output(now, self.boot_id, self.rssi, self.buffers, writer)
    }

    fn published(&mut self, now: u32) {
        #[cfg(feature = "panel-link")]
        self.state.panel.published();
        if self.state.reboot_after_reply && self.state.command_reply == 0 {
            self.state.reboot_after_reply = false;
            self.state.pending_reboot = Some(now.wrapping_add(200));
        }
    }
}

/// The product's single MQTT session. The firmware polls it from one task or
/// SDK callback using the crate's statically allocated packet buffers.
pub struct MqttRuntime {
    client: MqttClient,
    product: ProductSession,
    station_ip: Option<[u8; 4]>,
}

impl MqttRuntime {
    pub const fn new() -> Self {
        Self {
            client: MqttClient::new(),
            product: ProductSession::new(),
            station_ip: None,
        }
    }

    #[cfg_attr(all(feature = "panel-link", feature = "sdk-hosted"), inline(never))]
    pub fn poll(&mut self, now: u32, station: WifiStationStatus) {
        let _ = BUFFERS.try_with(|buf| self.step(now, station, buf));
    }

    fn step(&mut self, now: u32, station: WifiStationStatus, buf: &mut Buffers) {
        if let Some(when) = self.product.pending_reboot {
            if (now.wrapping_sub(when) as i32) >= 0 {
                self.product.pending_reboot = None;
                self.product.reboot_after_reply = false;
                if device::with_sys_control(|sys| sys.reboot()).is_err() {
                    kwarn!("[MQTT] Requested reboot failed");
                }
                return;
            }
        }

        let (ready, host, port, restart, client_id, boot_id) = with_iot_state(|st| {
            let mut host = FixedStr::<16>::new();
            host.set_str(st.config.mqtt_host_str());
            let restart = st.restart_mqtt;
            st.restart_mqtt = false;
            (
                st.config_ready,
                host,
                st.config.mqtt_port,
                restart,
                st.mqtt_client_id,
                st.boot_id,
            )
        });

        let mut will_payload = FixedStr::<96>::new();
        let _ = write!(
            will_payload,
            "{{\"deviceId\":\"{}\",\"online\":false}}",
            DEVICE_ID
        );
        // A changed DHCP address can invalidate TCP without an observed
        // disconnected station snapshot. Disable this one poll to discard
        // the old socket and its backoff before connecting on the new route.
        let station_ip = station.connected.then_some(station.ip);
        let address_changed =
            self.station_ip.is_some() && station_ip.is_some() && self.station_ip != station_ip;
        self.station_ip = station_ip;
        let config = ConnectionOptions {
            enabled: ready && station.connected && !address_changed && !host.as_str().is_empty(),
            restart,
            host: host.as_str(),
            port,
            client_id: client_id.as_str(),
            subscription: Some(TOPIC_COMMANDS),
            will: Some(MqttWill {
                topic: TOPIC_STATUS,
                payload: will_payload.as_bytes(),
                qos: 1,
                retain: true,
            }),
            keep_alive_secs: 20,
            retry_ms: MQTT_RETRY_MS,
        };
        let mut app = ProductCallbacks {
            state: &mut self.product,
            buffers: &mut buf.product,
            boot_id: boot_id.as_str(),
            rssi: station.rssi,
        };
        if let Err(error) =
            self.client
                .poll(now, config, &mut buf.client, &mut DeviceTransport, &mut app)
        {
            kwarn!("[MQTT] Session interrupted ({:?}); retrying", error);
        }
    }

    pub fn poll_scan(&mut self, now: u32, connected: bool) {
        let _ = BUFFERS.try_with(|buf| {
            if self.product.scan_ready {
                // Exactly one deferred scan payload while the current packet
                // is being drained. The connection timeout bounds this wait.
                return;
            }
            buf.product.payload.clear();
            if poll_scan(now, connected, || {
                telemetry::try_execute_scan_into_json(&mut buf.product.payload)
            }) {
                self.product.scan_ready = self.client.is_connected();
            }
        });
    }

    #[cfg(feature = "ota")]
    pub fn report_ota(&mut self, evt: &OtaStepEvent) {
        if self.client.is_connected() {
            if let OtaStepEvent::Progress {
                command_id,
                status,
                progress,
                message,
            } = evt
            {
                self.product.ota_report = Some(OtaReport {
                    command_id: *command_id,
                    status,
                    progress: *progress,
                    message: *message,
                });
            }
        }
    }
}

impl Default for MqttRuntime {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // This product deliberately shares one device state and one MQTT agent.
    // Test the command and callback sequence together in the same instance.
    #[test]
    fn product_commands_and_reply_state_preserve_the_wire_contract() {
        let _guard = crate::reset_test_state();
        let mut buffers = ProductBuffers {
            payload: FixedStr::new(),
            ack: FixedStr::new(),
            event: FixedStr::new(),
        };
        let led = br#"{"commandId":"c-1","type":"LED","action":"SOS"}"#;
        assert!(
            process_mqtt_command(TOPIC_STATUS, led, 0, &mut buffers.ack, &mut buffers.event,)
                .is_none()
        );
        assert!(process_mqtt_command(
            TOPIC_COMMANDS,
            &[0xff],
            0,
            &mut buffers.ack,
            &mut buffers.event,
        )
        .is_none());
        assert!(process_mqtt_command(
            TOPIC_COMMANDS,
            &[b' '; 512],
            0,
            &mut buffers.ack,
            &mut buffers.event,
        )
        .is_none());

        let flags = process_mqtt_command(
            TOPIC_COMMANDS,
            led,
            10,
            &mut buffers.ack,
            &mut buffers.event,
        )
        .unwrap();
        assert!(flags.publish_status && flags.has_event && !flags.reboot_after);
        assert!(buffers.ack.as_str().contains("\"commandId\":\"c-1\""));
        assert!(buffers.ack.as_str().contains("\"success\":true"));
        assert!(buffers.ack.as_str().contains("\"ledState\":\"SOS\""));
        assert!(buffers.event.as_str().contains("\"category\":\"LED\""));
        assert_eq!(with_iot_state(|s| s.led.state_name()), "SOS");

        let duplicate = br#"{"commandId":"c-1","type":"LED","action":"OFF"}"#;
        assert!(process_mqtt_command(
            TOPIC_COMMANDS,
            duplicate,
            20,
            &mut buffers.ack,
            &mut buffers.event,
        )
        .is_none());
        assert_eq!(with_iot_state(|s| s.led.state_name()), "SOS");

        let wifi_config =
            br#"{"commandId":"c-2","type":"WIFI_CONFIG","enabled":false,"intervalSec":30}"#;
        let flags = process_mqtt_command(
            TOPIC_COMMANDS,
            wifi_config,
            30,
            &mut buffers.ack,
            &mut buffers.event,
        )
        .unwrap();
        assert!(!flags.publish_status && !flags.has_event && !flags.reboot_after);
        assert!(buffers.ack.as_str().contains("\"success\":true"));
        assert_eq!(
            with_iot_state(|s| (s.probe.periodic_enabled, s.probe.interval_sec())),
            (false, 30)
        );

        let scan = br#"{"commandId":"c-3","type":"WIFI_SCAN"}"#;
        let flags = process_mqtt_command(
            TOPIC_COMMANDS,
            scan,
            40,
            &mut buffers.ack,
            &mut buffers.event,
        )
        .unwrap();
        assert!(!flags.publish_status && !flags.has_event && !flags.reboot_after);
        assert!(buffers.ack.as_str().contains("\"success\":false"));
        assert!(!with_iot_state(|s| s.probe.scanning_requested));

        let ota = br#"{"commandId":"c-4","type":"OTA","version":"2.1","url":"http://192.168.1.1/app.bin","size":4096}"#;
        let flags = process_mqtt_command(
            TOPIC_COMMANDS,
            ota,
            50,
            &mut buffers.ack,
            &mut buffers.event,
        )
        .unwrap();
        assert!(flags.has_event && !flags.reboot_after);
        #[cfg(feature = "ota")]
        {
            assert!(buffers.ack.as_str().contains("\"success\":true"));
            assert!(with_iot_state(|s| s.ota_busy() && s.probe.paused_for_ota));
        }
        #[cfg(not(feature = "ota"))]
        {
            assert!(buffers.ack.as_str().contains("\"success\":false"));
            assert!(buffers.ack.as_str().contains("OTA service disabled"));
            assert!(!with_iot_state(|s| s.probe.paused_for_ota));
        }

        let mut session = ProductSession::new();
        let mut callbacks = ProductCallbacks {
            state: &mut session,
            buffers: &mut buffers,
            boot_id: "test-boot",
            rssi: -60,
        };
        callbacks.connected(100);
        assert!(with_iot_state(|s| s.mqtt_connected));
        assert!(!callbacks.can_receive());
        assert_eq!(
            callbacks.state.birth,
            BIRTH_STATUS | BIRTH_DIAG | BIRTH_VISIT | BIRTH_EVENT
        );
        callbacks.state.birth = 0;
        assert!(callbacks.can_receive());

        // Reboot remains deferred until the ACK and event have left the
        // application queue (or the existing two-second fallback expires).
        let reboot = br#"{"commandId":"c-5","type":"REBOOT"}"#;
        let now = u32::MAX - 100;
        callbacks.received(now, TOPIC_COMMANDS, reboot);
        assert_eq!(callbacks.state.command_reply, CMD_ACK | CMD_EVENT);
        assert_eq!(
            callbacks.state.pending_reboot,
            Some(now.wrapping_add(2_000))
        );
        assert!(!callbacks.can_receive());
        callbacks.state.command_reply = CMD_EVENT;
        callbacks.published(now.wrapping_add(20));
        assert_eq!(
            callbacks.state.pending_reboot,
            Some(now.wrapping_add(2_000))
        );
        callbacks.state.command_reply = 0;
        callbacks.published(now.wrapping_add(30));
        assert_eq!(callbacks.state.pending_reboot, Some(now.wrapping_add(230)));
        callbacks.disconnected();
        assert!(!with_iot_state(|s| s.mqtt_connected));
        assert_eq!(callbacks.state.command_reply, 0);
    }
}
