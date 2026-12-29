//! Coordinate scans, update progress and the board reboot handoff.
use super::with_iot_state;
use gienah_os_core::{device, kwarn};
use gienah_service::ota::OtaStepEvent;

/// Return true when a reboot was requested. Report outside the state lock.
pub fn poll_ota(now: u32, mut report: impl FnMut(&OtaStepEvent)) -> bool {
    #[cfg(feature = "mqtt")]
    if let Some(pushed) = with_iot_state(|st| st.pending_ota_event.take()) {
        report(&pushed);
    }
    let event = with_iot_state(|st| {
        let ev = st.ota.step(now);
        if !st.ota.is_busy() && st.probe.paused_for_ota {
            st.probe.resume_after_ota(now);
        }
        ev
    });
    report(&event);
    if let OtaStepEvent::TriggerReboot {
        ota_offset,
        image_size,
    } = event
    {
        let result =
            device::with_sys_control(|sys| sys.apply_ota_and_reboot(ota_offset, image_size));
        if result.is_err() {
            let failure = with_iot_state(|st| st.ota.reboot_failed());
            report(&failure);
            kwarn!("[OTA] Boot handoff failed");
        }
        return true;
    }
    false
}
