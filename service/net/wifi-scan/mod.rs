//! 2.4 GHz Wi-Fi access point scanning and periodic scan scheduling.

use gienah_hal::{HalError, WifiApInfo, WifiStationStatus};
use gienah_kernel::Mutex;

use gienah_os_core::{cell::SyncCell, device};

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

/// Scan using a shared, bounded scratch buffer on `net0`.
/// `consume` receives a station snapshot, the APs stored in the buffer, and
/// the total number observed. It runs after the network driver lease is
/// released, while the scratch buffer remains reserved for this call.
#[inline(never)]
pub fn try_scan<R>(
    consume: impl FnOnce(&WifiStationStatus, &[WifiApInfo], usize) -> Result<R, HalError>,
) -> Result<R, HalError> {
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
                let station = net.station_status();
                let (stored, total) = net.scan_networks(aps)?;
                Ok((station, stored, total))
            })?;
            consume(&station, &aps[..stored.min(aps.len())], total_found)
        })
        .ok_or(HalError::Timeout)?
}
