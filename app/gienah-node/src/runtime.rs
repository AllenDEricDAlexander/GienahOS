//! Coordinate provisioning, remote commands, updates and scans in one worker.
#[cfg(feature = "mqtt")]
use crate::mqtt::MqttRuntime;
use gienah_hal::WifiStationStatus;

pub struct NetworkRuntime {
    #[cfg(feature = "mqtt")]
    mqtt: MqttRuntime,
}

impl NetworkRuntime {
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "mqtt")]
            mqtt: MqttRuntime::new(),
        }
    }

    #[cfg_attr(all(feature = "panel-link", feature = "sdk-hosted"), inline(never))]
    pub fn poll(&mut self, now: u32, station: WifiStationStatus) {
        #[cfg(feature = "web")]
        let changed = crate::provisioning::poll(now, station.connected);
        #[cfg(not(feature = "web"))]
        let changed = false;

        // Joining or switching into the portal invalidates the station
        // snapshot. Tear down MQTT before reporting the new link state.
        let station = if changed {
            WifiStationStatus::disconnected()
        } else {
            station
        };
        #[cfg(feature = "mqtt")]
        self.mqtt.poll(now, station);
        #[cfg(feature = "panel-link")]
        {
            let (mqtt, updating) =
                crate::with_iot_state(|s| (s.mqtt_connected, s.ota_busy() || s.changing_network()));
            crate::panel::network(
                now,
                station.connected,
                station.connected && mqtt,
                station.rssi,
                updating,
            );
        }
        if !changed {
            self.background(now, station.connected);
        }
    }

    // SDK callbacks share a small stack. Keep the OTA and scan scratch
    // space out of the MQTT packet/command path even under release LTO.
    #[cfg_attr(all(feature = "panel-link", feature = "sdk-hosted"), inline(never))]
    fn background(&mut self, now: u32, connected: bool) {
        #[cfg(feature = "ota")]
        if crate::update::poll_ota(now, |event| {
            #[cfg(feature = "mqtt")]
            self.mqtt.report_ota(event);
            #[cfg(not(feature = "mqtt"))]
            let _ = event;
        }) {
            return;
        }

        #[cfg(feature = "mqtt")]
        self.mqtt.poll_scan(now, connected);
        #[cfg(not(feature = "mqtt"))]
        crate::wifi_probe::poll_scan_count(now, connected);
    }
}

impl Default for NetworkRuntime {
    fn default() -> Self {
        Self::new()
    }
}
