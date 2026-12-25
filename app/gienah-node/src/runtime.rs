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

    pub fn poll(&mut self, now: u32, station: WifiStationStatus) {
        #[cfg(feature = "web")]
        if crate::provisioning::poll(now, station.connected) {
            return;
        }
        #[cfg(feature = "mqtt")]
        self.mqtt.poll(now, station);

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
        self.mqtt.poll_scan(now, station.connected);
        #[cfg(not(feature = "mqtt"))]
        crate::wifi_probe::poll_scan_count(now, station.connected);
    }
}

impl Default for NetworkRuntime {
    fn default() -> Self {
        Self::new()
    }
}
