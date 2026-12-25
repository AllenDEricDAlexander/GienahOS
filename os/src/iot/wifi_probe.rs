//! 2.4 GHz Wi-Fi Access Point Probe & Periodic Scanner (`wifi_probe.h` & `WifiScanMessage` Parity).

use core::cell::UnsafeCell;
use core::fmt::Write;
use gienah_hal::WifiApInfo;
use gienah_kernel::Mutex;

use crate::device;
use crate::iot::config::DEVICE_ID;
use crate::iot::json::write_json_escaped;

pub const MAX_REPORT_APS: usize = 12;

struct SyncAps(UnsafeCell<[WifiApInfo; MAX_REPORT_APS]>);
unsafe impl Sync for SyncAps {}

static SCAN_APS_LOCK: Mutex<()> = Mutex::new(());
static SCAN_APS_SCRATCH: SyncAps =
    SyncAps(UnsafeCell::new([WifiApInfo::empty(); MAX_REPORT_APS]));

pub struct WifiProbeState {
    pub periodic_enabled: bool,
    pub scanning_requested: bool,
    pub paused_for_ota: bool,
    pub interval_ms: u32,
    pub last_scan_ms: u32,
    pub last_ap_count: i32,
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
        if self.paused_for_ota || self.scanning_requested || !wifi_connected {
            return false;
        }
        self.scanning_requested = true;
        true
    }

    pub fn pause_for_ota(&mut self) {
        self.paused_for_ota = true;
        self.scanning_requested = false;
    }

    pub fn resume_after_ota(&mut self, now_ms: u32) {
        self.paused_for_ota = false;
        self.last_scan_ms = now_ms;
    }

    pub fn should_run_now(&mut self, wifi_connected: bool, now_ms: u32) -> bool {
        if self.paused_for_ota || !wifi_connected {
            return false;
        }
        if self.scanning_requested {
            self.scanning_requested = false;
            self.last_scan_ms = now_ms;
            return true;
        }
        if self.periodic_enabled && now_ms.wrapping_sub(self.last_scan_ms) >= self.interval_ms {
            self.last_scan_ms = now_ms;
            return true;
        }
        false
    }
}

/// Execute a 2.4 GHz AP scan over `net0` and format `WifiScanMessage` JSON into `json_out`,
/// returning `Ok(total_found)` without allocating `[WifiApInfo; 12]` on the caller's stack.
#[inline(never)]
pub fn execute_scan_into_json(json_out: &mut dyn Write) -> Result<usize, ()> {
    let _guard = if gienah_kernel::current_task_id().is_some() {
        Some(
            SCAN_APS_LOCK
                .lock(gienah_kernel::Timeout::from_ms(1_000))
                .map_err(|_| ())?,
        )
    } else {
        None
    };

    let aps = unsafe { &mut *SCAN_APS_SCRATCH.0.get() };
    let (station, stored, total_found) = device::with_net(|net| {
        let st = net.station_status();
        let (stored, total) = net.scan_networks(aps)?;
        Ok((st, stored, total))
    })
    .map_err(|_| ())?;

    let _ = write!(json_out, "{{\"deviceId\":\"{}\",\"connectedSsid\":\"", DEVICE_ID);
    write_json_escaped(json_out, station.ssid_str());
    let _ = write!(
        json_out,
        "\",\"connectedRssi\":{},\"connectedChannel\":{},\"totalFound\":{},\"aps\":[",
        station.rssi, station.channel, total_found
    );

    for (k, ap) in aps.iter().take(stored).enumerate() {
        if k > 0 {
            let _ = json_out.write_str(",");
        }
        let _ = json_out.write_str("{\"ssid\":\"");
        write_json_escaped(json_out, ap.ssid_str());
        let _ = write!(
            json_out,
            "\",\"bssid\":\"{}\",\"rssi\":{},\"channel\":{},\"encryption\":\"{}\"}}",
            ap.bssid_str(),
            ap.rssi,
            ap.channel,
            ap.encryption.as_str()
        );
    }
    let _ = json_out.write_str("]}");
    Ok(total_found)
}
