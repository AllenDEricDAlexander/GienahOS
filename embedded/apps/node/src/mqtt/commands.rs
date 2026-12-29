//! Product-specific MQTT command handler.

use super::{telemetry, topics::TOPIC_COMMANDS};
use crate::{diagnostics, with_iot_state};
use gienah_os_core::device;
use gienah_service::json::{extract_json_bool, extract_json_i64, extract_json_str, FixedStr};

#[derive(Debug, Clone, Copy)]
pub struct MqttCmdFlags {
    pub publish_status: bool,
    pub publish_diagnostics: bool,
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

    // A Server commit receipt is neither an actuator command nor an ACK to echo.
    #[cfg(feature = "panel-link")]
    if json_s.starts_with("{\"panelStored\":") {
        crate::panel::mqtt::stored(now_ms, json_s);
        return None;
    }

    let mut cid_buf = [0u8; 40];
    let mut typ_buf = [0u8; 20];
    let command_id = extract_json_str(json_s, "commandId", &mut cid_buf)?;
    let cmd_type = extract_json_str(json_s, "type", &mut typ_buf)?;

    #[cfg(feature = "panel-link")]
    if cmd_type == "PANEL_BRIGHTNESS" {
        let blocked = with_iot_state(|st| st.ota_busy() || st.changing_network());
        // Only immediate rejection or a completed duplicate can answer now.
        // New commands are acknowledged asynchronously by the UART owner.
        return crate::panel::mqtt::receive(now_ms, json_s, blocked, ack_out).then_some(
            MqttCmdFlags {
                publish_status: false,
                publish_diagnostics: false,
                has_event: false,
                reboot_after: false,
            },
        );
    }

    #[cfg(feature = "panel-link")]
    if cmd_type == "PANEL_VISION" {
        let blocked = with_iot_state(|st| st.ota_busy() || st.changing_network());
        return crate::panel::mqtt::receive_vision(now_ms, command_id, json_s, blocked, ack_out)
            .then_some(MqttCmdFlags {
                publish_status: false,
                publish_diagnostics: false,
                has_event: false,
                reboot_after: false,
            });
    }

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
        let mut publish_diagnostics = false;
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
                telemetry::build_ack_json(ack_out, command_id, "LED", ok, st.led.state_name(), msg);
                if ok {
                    publish_status = true;
                    telemetry::build_event_json(evt_out, "INFO", "LED", action);
                    has_event = true;
                }
            }
            "OTA" => {
                let mut ver_b = [0u8; 24];
                let mut url_b = [0u8; 160];
                let ver = extract_json_str(json_s, "version", &mut ver_b).unwrap_or("unknown");
                let url = extract_json_str(json_s, "url", &mut url_b).unwrap_or("");
                let sz = extract_json_i64(json_s, "size", 0).max(0) as u32;
                #[cfg(feature = "ota")]
                let ok = !st.changing_network() && st.ota.schedule(command_id, ver, url, sz);
                #[cfg(not(feature = "ota"))]
                let ok = {
                    let _ = (ver, url, sz);
                    false
                };
                if ok {
                    st.probe.pause_for_ota();
                }
                let msg = if ok {
                    "OTA scheduled"
                } else if !cfg!(feature = "ota") {
                    "OTA service disabled"
                } else {
                    "OTA rejected or busy"
                };
                telemetry::build_ack_json(ack_out, command_id, "OTA", ok, st.led.state_name(), msg);
                telemetry::build_event_json(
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
                telemetry::build_ack_json(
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
                telemetry::build_ack_json(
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
                telemetry::build_ack_json(
                    ack_out,
                    command_id,
                    "SELF_TEST",
                    ok,
                    st.led.state_name(),
                    summary.as_str(),
                );
                telemetry::build_event_json(
                    evt_out,
                    if ok { "INFO" } else { "WARN" },
                    "SELF_TEST",
                    summary.as_str(),
                );
                has_event = true;
            }
            "DIAG_SYNC" => {
                telemetry::build_ack_json(
                    ack_out,
                    command_id,
                    "DIAG_SYNC",
                    true,
                    st.led.state_name(),
                    "Diagnostics snapshot queued",
                );
                publish_diagnostics = true;
            }
            "REBOOT" => {
                telemetry::build_ack_json(
                    ack_out,
                    command_id,
                    "REBOOT",
                    true,
                    st.led.state_name(),
                    "Rebooting device",
                );
                telemetry::build_event_json(evt_out, "WARN", "REBOOT", "Remote reboot requested");
                has_event = true;
                reboot_after = true;
            }
            _ => {
                telemetry::build_ack_json(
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
            publish_diagnostics,
            has_event,
            reboot_after,
        })
    })
}
