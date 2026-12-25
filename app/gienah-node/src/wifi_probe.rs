//! Share periodic and on-demand scans across the local and remote controls.
use super::with_iot_state;
use gienah_hal::HalError;
use gienah_service::wifi_probe::try_scan;
pub use gienah_service::wifi_probe::WifiProbeState;

/// Poll an independent requested/periodic Wi-Fi scan, even with no MQTT
/// broker configured or connected. An SDK driver returns Timeout while its
/// asynchronous scan is pending and the worker polls it until a deadline.
pub fn poll_scan(
    now: u32,
    connected: bool,
    run_scan: impl FnOnce() -> Result<usize, HalError>,
) -> bool {
    let run = with_iot_state(|st| st.probe.should_run_now(connected, now));
    if !run {
        return false;
    }
    let scan = run_scan();
    with_iot_state(|st| match scan {
        Ok(found) => {
            st.probe.finish_scan(found as i32, now);
            true
        }
        Err(HalError::Timeout) => false,
        Err(_) => {
            st.probe.finish_scan(-1, now);
            false
        }
    })
}

/// A device without the MQTT agent only needs the number of nearby APs.
pub fn poll_scan_count(now: u32, connected: bool) {
    poll_scan(now, connected, || try_scan(|_, _, total| Ok(total)));
}
