//! Local device control through the optional shell.

use super::config::{self, DEVICE_ID, FIRMWARE_VERSION};
#[cfg(feature = "web")]
use super::provisioning;
use super::{diagnostics, enabled_services, interaction, wake_network, with_iot_state};
use core::fmt::Write;
#[cfg(feature = "mqtt")]
use gienah_hal::parse_ipv4;
use gienah_kernel::{tick_count, KernelError};
use gienah_os_core::device;
use gienah_service::shell;

pub fn register() -> Result<(), KernelError> {
    shell::register_command_with_secret(
        "iot",
        "Control Gienah Node (status/wifi/mqtt/led/scan/selftest)",
        cmd_iot,
        |prefix| shell::secret_after_subcommand(prefix, b"wifi", 1),
    )
}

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
            let (web, mqtt, ota) = enabled_services();
            let _ = writeln!(out, "Services: web={} mqtt={} ota={}", web, mqtt, ota);
            with_iot_state(|st| {
                let _ = writeln!(
                    out,
                    "Gienah Node [{} | {}]: boot={} visits={} pwd_changed={}",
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
                    st.ota_status(),
                    st.ota_progress(),
                    st.probe.last_ap_count
                );
            });
        }
        "wifi" => {
            let (ssid, pass) = split_word(rest);
            if !config::valid_wifi_credentials(ssid, pass) {
                let _ = writeln!(out, "Usage: iot wifi <ssid> <password>");
                return;
            }
            if with_iot_state(|st| st.http_reply_pending() || st.ota_busy()) {
                let _ = writeln!(out, "Network change busy");
                return;
            }
            match device::with_net(|net| net.connect_ap(ssid, pass)) {
                Ok(ip) => {
                    let saved = with_iot_state(|st| {
                        let mut next = st.config;
                        next.set_wifi_credentials(ssid, pass);
                        st.restart_mqtt = true;
                        #[cfg(feature = "web")]
                        {
                            st.http_rebind = true;
                            st.wifi_phase = provisioning::Phase::Joining(tick_count());
                        }
                        st.replace_config(next).is_ok()
                    });
                    wake_network();
                    let _ = writeln!(
                        out,
                        "IoT Wi-Fi association: '{}' IP={}.{}.{}.{} ({})",
                        ssid,
                        ip[0],
                        ip[1],
                        ip[2],
                        ip[3],
                        if saved {
                            "persisted"
                        } else {
                            "Flash save failed; runtime only"
                        }
                    );
                }
                Err(e) => {
                    let _ = writeln!(out, "IoT Wi-Fi connect failed: {:?}", e);
                }
            }
        }
        #[cfg(not(feature = "mqtt"))]
        "mqtt" => {
            let _ = writeln!(out, "MQTT disabled in this firmware");
        }
        #[cfg(feature = "mqtt")]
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
                if st.replace_config(next).is_ok() {
                    st.restart_mqtt = true;
                    true
                } else {
                    false
                }
            });
            if saved {
                wake_network();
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
                wake_network();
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
            wake_network();
            let _ = writeln!(out, "IoT visit recorded: count={}", count);
        }
        "scan" => {
            let station =
                device::with_net(|net| Ok(net.station_status().connected)).unwrap_or(false);
            let queued = with_iot_state(|st| st.probe.trigger_scan(station));
            if queued {
                wake_network();
                let _ = writeln!(out, "Wi-Fi scan scheduled; see iot status for the AP count");
            } else {
                let _ = writeln!(out, "Wi-Fi scan busy, paused, or offline");
            }
        }
        #[cfg(feature = "ota")]
        "ota" => {
            let (url, size_s) = split_word(rest);
            let size = size_s.parse::<u32>().unwrap_or(0);
            let scheduled = with_iot_state(|st| {
                if !st.changing_network() && st.ota.schedule("shell", "unknown", url, size) {
                    st.probe.pause_for_ota();
                    true
                } else {
                    false
                }
            });
            if scheduled {
                wake_network();
                let _ = writeln!(out, "OTA scheduled");
            } else {
                let _ = writeln!(out, "OTA rejected or busy (usage: iot ota <url> [size])");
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
        "reset-wifi" => match interaction::clear_wifi_credentials() {
            Ok(()) => {
                let _ = writeln!(
                    out,
                    "Cleared device Wi-Fi settings. External modem storage is separate."
                );
            }
            Err(e) => {
                let _ = writeln!(out, "Wi-Fi credential reset failed: {:?}", e);
            }
        },
        _ => {
            let _ = writeln!(
                out,
                "Usage: iot [status | wifi <ssid> <pass> | mqtt <ip> [port] | led <mode> | visit | scan | selftest | reset-wifi | ota <url> [size]]"
            );
        }
    }
}
