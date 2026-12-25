//! JSON formats published by the device to the broker.
use crate::{
    config::{BUILD_TIME, DEVICE_ID, FIRMWARE_TAG, FIRMWARE_VERSION, TARGET_MODEL},
    diagnostics::collect_metrics,
};
use core::fmt::Write;
use gienah_hal::{HalError, WifiApInfo, WifiStationStatus};
use gienah_os_core::kernel::tick_count;
use gienah_service::{
    json::{write_json_escaped, FixedStr},
    wifi_probe::try_scan,
};

pub(crate) const PAYLOAD_BYTES: usize = 1152;

/// Format `VisitMessage` JSON (`iot/devices/esp8266-001/visits`).
pub fn build_visit_json(out: &mut dyn Write, boot_id: &str, count: u32, path: &str) {
    let _ = write!(
        out,
        "{{\"deviceId\":\"{}\",\"bootId\":\"{}\",\"count\":{},\"path\":\"",
        DEVICE_ID, boot_id, count
    );
    write_json_escaped(out, path);
    let _ = write!(out, "\",\"uptimeMs\":{}}}", tick_count());
}

/// Format `DeviceStatusMessage` JSON (`iot/devices/esp8266-001/status`, retained).
pub fn build_device_status_json(
    out: &mut dyn Write,
    online: bool,
    boot_id: &str,
    led_state: &str,
    rssi: i8,
) {
    let m = collect_metrics();
    let _ = write!(
        out,
        "{{\"deviceId\":\"{}\",\"online\":{},\"bootId\":\"{}\",\"targetModel\":\"{}\",\
         \"firmwareVersion\":\"{}\",\"firmwareTag\":\"{}\",\"buildTime\":\"{}\",\
         \"ledState\":\"{}\",\"freeSketchSpace\":{},\"rssi\":{}}}",
        DEVICE_ID,
        if online { "true" } else { "false" },
        boot_id,
        TARGET_MODEL,
        FIRMWARE_VERSION,
        FIRMWARE_TAG,
        BUILD_TIME,
        led_state,
        m.free_ota_space,
        rssi
    );
}

/// Format `DiagnosticsMessage` JSON (`iot/devices/esp8266-001/diagnostics`).
pub fn build_diagnostics_json(out: &mut dyn Write, boot_id: &str, led_state: &str, rssi: i8) {
    let m = collect_metrics();
    let _ = write!(
        out,
        "{{\"deviceId\":\"{}\",\"bootId\":\"{}\",\"targetModel\":\"{}\",\
         \"firmwareVersion\":\"{}\",\"firmwareTag\":\"{}\",\"buildTime\":\"{}\",\
         \"cpuFreqMHz\":{},\"freeHeap\":{},\"maxFreeBlockSize\":{},\"heapFragmentation\":{},\
         \"flashSize\":{},\"sketchSize\":{},\"freeSketchSpace\":{},\"uptimeMs\":{},\
         \"rssi\":{},\"ledState\":\"{}\",\"resetReason\":\"{}\"}}",
        DEVICE_ID,
        boot_id,
        TARGET_MODEL,
        FIRMWARE_VERSION,
        FIRMWARE_TAG,
        BUILD_TIME,
        m.cpu_mhz,
        m.free_heap,
        m.max_free_block,
        m.heap_frag,
        m.flash_size,
        m.sketch_size,
        m.free_ota_space,
        tick_count(),
        rssi,
        led_state,
        m.reset_reason
    );
}

/// Format `DeviceEventMessage` JSON (`iot/devices/esp8266-001/events`).
pub fn build_event_json(out: &mut dyn Write, level: &str, category: &str, message: &str) {
    let _ = write!(
        out,
        "{{\"deviceId\":\"{}\",\"firmwareVersion\":\"{}\",\"level\":\"{}\",\"category\":\"{}\",\"message\":\"",
        DEVICE_ID, FIRMWARE_VERSION, level, category
    );
    write_json_escaped(out, message);
    let _ = write!(out, "\",\"uptimeMs\":{}}}", tick_count());
}

/// Format `AckMessage` JSON (`iot/devices/esp8266-001/ack`).
pub fn build_ack_json(
    out: &mut dyn Write,
    command_id: &str,
    cmd_type: &str,
    success: bool,
    led_state: &str,
    message: &str,
) {
    let _ = write!(out, "{{\"deviceId\":\"{}\",\"commandId\":\"", DEVICE_ID);
    write_json_escaped(out, command_id);
    let _ = write!(
        out,
        "\",\"type\":\"{}\",\"success\":{},\"ledState\":\"{}\",\"message\":\"",
        cmd_type,
        if success { "true" } else { "false" },
        led_state
    );
    write_json_escaped(out, message);
    let _ = write!(out, "\"}}");
}

/// Format `OtaProgressMessage` JSON (`iot/devices/esp8266-001/ota/progress`).
pub fn build_ota_progress_json(
    out: &mut dyn Write,
    command_id: &str,
    status: &str,
    progress: i32,
    message: &str,
) {
    let _ = write!(out, "{{\"deviceId\":\"{}\",\"commandId\":\"", DEVICE_ID);
    write_json_escaped(out, command_id);
    let _ = write!(
        out,
        "\",\"status\":\"{}\",\"progress\":{},\"message\":\"",
        status, progress
    );
    write_json_escaped(out, message);
    let _ = write!(out, "\"}}");
}

pub fn execute_scan_into_json(out: &mut dyn Write) -> Result<usize, ()> {
    try_execute_scan_into_json(out).map_err(|_| ())
}

#[inline(never)]
pub fn try_execute_scan_into_json(json_out: &mut dyn Write) -> Result<usize, HalError> {
    try_scan(|station, aps, total_found| write_scan(json_out, station, aps, total_found))
}

fn write_scan(
    json_out: &mut dyn Write,
    station: &WifiStationStatus,
    aps: &[WifiApInfo],
    total_found: usize,
) -> Result<usize, HalError> {
    // The broker payload is bounded. Build complete AP objects and
    // leave room for the closing delimiters instead of truncating JSON.
    let mut item = FixedStr::<216>::new();
    let _ = item.write_str("{\"deviceId\":\"");
    write_json_escaped(&mut item, DEVICE_ID);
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
    let mut remaining = PAYLOAD_BYTES
        .saturating_sub(item.as_bytes().len())
        .saturating_sub(2);
    for (k, ap) in aps.iter().enumerate() {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use gienah_hal::WifiEncryption;

    #[test]
    fn bounded_scan_reports_total_and_only_complete_access_points() {
        let station = WifiStationStatus::disconnected();
        let mut out = FixedStr::<PAYLOAD_BYTES>::new();
        write_scan(&mut out, &station, &[], 0).unwrap();
        assert!(out.as_str().ends_with(r#""totalFound":0,"aps":[]}"#));
        let ap = WifiApInfo::from_parts(
            r#"Lab "Test""#,
            "00:11:22:33:44:55",
            -70,
            6,
            WifiEncryption::Wpa2Psk,
        );
        out.clear();
        assert_eq!(write_scan(&mut out, &station, &[ap; 12], 20), Ok(20));
        let body = out.as_str();
        assert!(body.contains(r#""totalFound":20"#));
        let n = body.matches(r#"{"ssid":"Lab \"Test\"""#).count();
        assert!((1..12).contains(&n));
        assert_eq!(n, body.matches(r#""encryption":"WPA2_PSK"}"#).count());
        assert!(body.ends_with("}]}"));
    }
}
