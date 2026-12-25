//! Product MQTT policy. Transport, framing, subscription, reconnect and
//! send deadlines belong to gienah-service::mqtt_client.

use super::*;
use gienah_hal::{HalError, WifiStationStatus};
use gienah_service::mqtt_client::{
    Application, ClientBuffers, ConnectionOptions, DeviceTransport, MqttClient, PacketWriter,
};

struct ProductBuffers {
    payload: FixedStr<1152>,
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
const SYNC_VISIT: u8 = 1;
const SYNC_DIAG: u8 = 2;
const BIRTH_STATUS: u8 = 1;
const BIRTH_DIAG: u8 = 2;
const BIRTH_VISIT: u8 = 4;
const BIRTH_EVENT: u8 = 8;

struct ProductSession {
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
            diagnostics::build_device_status_json(p, true, boot_id, led, rssi);
            writer.publish(TOPIC_STATUS, p.as_bytes(), true)?;
            self.command_reply &= !CMD_STATUS;
            return Ok(());
        }
        if self.command_reply & CMD_EVENT != 0 {
            writer.publish(TOPIC_EVENTS, buf.event.as_bytes(), false)?;
            self.command_reply &= !CMD_EVENT;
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
                    diagnostics::build_device_status_json(p, true, boot_id, led, rssi);
                    (TOPIC_STATUS, true)
                }
                BIRTH_DIAG => {
                    let led = with_iot_state(|st| st.led.state_name());
                    diagnostics::build_diagnostics_json(p, boot_id, led, rssi);
                    (TOPIC_DIAGNOSTICS, false)
                }
                BIRTH_VISIT => {
                    let visits = with_iot_state(|st| {
                        st.pending_visit_publish = false;
                        st.page_visits
                    });
                    diagnostics::build_visit_json(p, boot_id, visits, "/sync");
                    (TOPIC_VISITS, false)
                }
                _ => {
                    diagnostics::build_event_json(p, "INFO", "MQTT", "Connected to broker");
                    (TOPIC_EVENTS, false)
                }
            };
            writer.publish(topic, p.as_bytes(), retain)?;
            return Ok(());
        }
        #[cfg(feature = "ota")]
        if let Some(report) = self.ota_report.take() {
            p.clear();
            diagnostics::build_ota_progress_json(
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
            diagnostics::build_visit_json(p, boot_id, visits, "/");
            writer.publish(TOPIC_VISITS, p.as_bytes(), false)?;
            self.last_sync_ms = now;
            return Ok(());
        }
        if status {
            p.clear();
            diagnostics::build_device_status_json(p, true, boot_id, led, rssi);
            writer.publish(TOPIC_STATUS, p.as_bytes(), true)?;
            return Ok(());
        }
        if !ota_busy && now.wrapping_sub(self.last_sync_ms) >= MQTT_SYNC_MS {
            self.last_sync_ms = now;
            self.sync |= SYNC_VISIT | SYNC_DIAG;
        }
        if self.sync & SYNC_VISIT != 0 {
            p.clear();
            diagnostics::build_visit_json(p, boot_id, visits, "/sync");
            writer.publish(TOPIC_VISITS, p.as_bytes(), false)?;
            self.sync &= !SYNC_VISIT;
            return Ok(());
        }
        if self.sync & SYNC_DIAG != 0 {
            p.clear();
            diagnostics::build_diagnostics_json(p, boot_id, led, rssi);
            writer.publish(TOPIC_DIAGNOSTICS, p.as_bytes(), false)?;
            self.sync &= !SYNC_DIAG;
            return Ok(());
        }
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
                | if flags.has_event { CMD_EVENT } else { 0 };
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
        if self.state.reboot_after_reply && self.state.command_reply == 0 {
            self.state.reboot_after_reply = false;
            self.state.pending_reboot = Some(now.wrapping_add(200));
        }
    }
}

pub(super) struct MqttRuntime {
    client: MqttClient,
    product: ProductSession,
}

impl MqttRuntime {
    pub(super) const fn new() -> Self {
        Self {
            client: MqttClient::new(),
            product: ProductSession::new(),
        }
    }

    pub(super) fn poll(&mut self, now: u32, station: WifiStationStatus) {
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
        let config = ConnectionOptions {
            enabled: ready && station.connected && !host.as_str().is_empty(),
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
        if self
            .client
            .poll(now, config, &mut buf.client, &mut DeviceTransport, &mut app)
            .is_err()
        {
            kwarn!("[MQTT] Session interrupted; retrying");
        }
    }

    pub(super) fn poll_scan(&mut self, now: u32, connected: bool) {
        let _ = BUFFERS.try_with(|buf| {
            if self.product.scan_ready {
                // Exactly one deferred scan payload while the current packet
                // is being drained. The connection timeout bounds this wait.
                return;
            }
            buf.product.payload.clear();
            if runtime::poll_scan(now, connected, &mut buf.product.payload) {
                self.product.scan_ready = self.client.is_connected();
            }
        });
    }

    #[cfg(feature = "ota")]
    pub(super) fn report_ota(&mut self, evt: &OtaStepEvent) {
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
