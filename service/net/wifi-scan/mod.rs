//! 2.4 GHz Wi-Fi Access Point Probe & Periodic Scanner (`wifi_probe.h` & `WifiScanMessage` Parity).

use core::fmt::Write;
use gienah_hal::{HalError, WifiApInfo};
use gienah_kernel::Mutex;

use crate::device;
use crate::json::write_json_escaped;
use gienah_os_core::cell::SyncCell;

pub const MAX_REPORT_APS: usize = 12;

static SCAN_APS_LOCK: Mutex<()> = Mutex::new(());
static SCAN_APS_SCRATCH: SyncCell<[WifiApInfo; MAX_REPORT_APS]> =
    SyncCell::new([WifiApInfo::empty(); MAX_REPORT_APS]);

pub struct WifiProbeState {
    pub periodic_enabled: bool,
    pub scanning_requested: bool,
    pub paused_for_ota: bool,
    pub interval_ms: u32,
    pub last_scan_ms: u32,
    pub last_ap_count: i32,
    started_ms: Option<u32>,
}

impl WifiProbeState {
    pub const fn new() -> Self {
        Self {
            periodic_enabled: true,
            scanning_requested: false,
            paused_for_ota: false,
            interval_ms: 60_000,
            last_scan_ms: 0,
            last_ap_count: 0,
            started_ms: None,
        }
    }

    pub fn set_config(&mut self, enabled: bool, interval_sec: u32, now_ms: u32) {
        self.periodic_enabled = enabled;
        if (15..=3_600).contains(&interval_sec) {
            self.interval_ms = interval_sec * 1_000;
        }
        self.last_scan_ms = now_ms;
    }

    pub const fn interval_sec(&self) -> u32 {
        self.interval_ms / 1_000
    }

    pub fn trigger_scan(&mut self, wifi_connected: bool) -> bool {
        if self.paused_for_ota
            || self.scanning_requested
            || self.started_ms.is_some()
            || !wifi_connected
        {
            return false;
        }
        self.scanning_requested = true;
        true
    }

    pub fn pause_for_ota(&mut self) {
        self.paused_for_ota = true;
        self.scanning_requested = false;
        self.started_ms = None;
    }

    pub fn resume_after_ota(&mut self, now_ms: u32) {
        self.paused_for_ota = false;
        self.last_scan_ms = now_ms;
    }

    pub const fn scan_in_progress(&self) -> bool {
        self.started_ms.is_some()
    }

    pub fn should_run_now(&mut self, wifi_connected: bool, now_ms: u32) -> bool {
        if !wifi_connected {
            if self.started_ms.is_some() || self.scanning_requested {
                self.finish_scan(-1, now_ms);
            }
            return false;
        }
        if self.paused_for_ota {
            return false;
        }
        if let Some(started) = self.started_ms {
            if now_ms.wrapping_sub(started) >= 15_000 {
                self.finish_scan(-1, now_ms);
                return false;
            }
            return true;
        }
        if self.scanning_requested
            || (self.periodic_enabled && now_ms.wrapping_sub(self.last_scan_ms) >= self.interval_ms)
        {
            self.scanning_requested = false;
            self.started_ms = Some(now_ms);
            return true;
        }
        false
    }

    pub fn finish_scan(&mut self, count: i32, now_ms: u32) {
        self.started_ms = None;
        self.scanning_requested = false;
        self.last_ap_count = count;
        self.last_scan_ms = now_ms;
    }
}

impl Default for WifiProbeState {
    fn default() -> Self {
        Self::new()
    }
}

/// Execute a 2.4 GHz AP scan over `net0` and format `WifiScanMessage` JSON into `json_out`,
/// returning `Ok(total_found)` without allocating `[WifiApInfo; 12]` on the caller's stack.
#[inline(never)]
pub fn try_execute_scan_into_json(
    device_id: &str,
    json_out: &mut dyn Write,
) -> Result<usize, HalError> {
    let _guard = if gienah_kernel::current_task_id().is_some() {
        Some(
            SCAN_APS_LOCK
                .lock(gienah_kernel::Timeout::from_ms(1_000))
                .map_err(|_| HalError::Timeout)?,
        )
    } else {
        None
    };

    SCAN_APS_SCRATCH
        .try_with(|aps| {
            let (station, stored, total_found) = device::with_net(|net| {
                let st = net.station_status();
                let (stored, total) = net.scan_networks(aps)?;
                Ok((st, stored, total))
            })?;

            // MQTT payload is capped at 1152 bytes. Build complete AP objects and
            // leave room for the closing delimiters instead of truncating JSON.
            let mut item = crate::json::FixedStr::<216>::new();
            let _ = item.write_str("{\"deviceId\":\"");
            write_json_escaped(&mut item, device_id);
            let _ = item.write_str("\",\"connectedSsid\":\"");
            write_json_escaped(&mut item, station.ssid_str());
            let _ = write!(
                item,
                "\",\"connectedRssi\":{},\"connectedChannel\":{},\"totalFound\":{},\"aps\":[",
                station.rssi, station.channel, total_found
            );
            json_out
                .write_str(item.as_str())
                .map_err(|_| HalError::ProtocolError)?;
            let mut remaining = 1152usize
                .saturating_sub(item.as_bytes().len())
                .saturating_sub(2);
            for (k, ap) in aps.iter().take(stored.min(aps.len())).enumerate() {
                item.clear();
                if k != 0 {
                    let _ = item.write_str(",");
                }
                let _ = item.write_str("{\"ssid\":\"");
                write_json_escaped(&mut item, ap.ssid_str());
                let _ = write!(
                    item,
                    "\",\"bssid\":\"{}\",\"rssi\":{},\"channel\":{},\"encryption\":\"{}\"}}",
                    ap.bssid_str(),
                    ap.rssi,
                    ap.channel,
                    ap.encryption.as_str()
                );
                if item.as_bytes().len() > remaining {
                    break;
                }
                json_out
                    .write_str(item.as_str())
                    .map_err(|_| HalError::ProtocolError)?;
                remaining -= item.as_bytes().len();
            }
            json_out
                .write_str("]}")
                .map_err(|_| HalError::ProtocolError)?;
            Ok(total_found)
        })
        .ok_or(HalError::Timeout)?
}
