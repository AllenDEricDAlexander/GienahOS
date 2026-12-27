//! JSON formats published by the device to the broker.
use crate::{
    config::{BUILD_TIME, DEVICE_ID, FIRMWARE_TAG, FIRMWARE_VERSION, TARGET_MODEL},
    diagnostics::{collect_metrics, JsonRssi},
    try_with_iot_state,
};
use core::fmt::Write;
use gienah_hal::{HalError, WifiApInfo, WifiStationStatus};
use gienah_os_core::{device, kernel::tick_count};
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
        "{{\"deviceId\":\"{}\",\"online\":{},\"panelLink\":{},\"bootId\":\"{}\",\"targetModel\":\"{}\",\
         \"firmwareVersion\":\"{}\",\"firmwareTag\":\"{}\",\"buildTime\":\"{}\",\
         \"runtimeMode\":\"{}\",\"cpuFreqMHz\":{},\"freeHeap\":{},\
         \"ledState\":\"{}\",\"freeSketchSpace\":{},\"rssi\":{}}}",
        DEVICE_ID,
        if online { "true" } else { "false" },
        cfg!(feature="panel-link"),
        boot_id,
        TARGET_MODEL,
        FIRMWARE_VERSION,
        FIRMWARE_TAG,
        BUILD_TIME,
        m.runtime_mode,
        m.cpu_mhz,
        m.free_heap,
        led_state,
        m.free_ota_space,
        JsonRssi(rssi)
    );
}

fn write_u32(out: &mut dyn Write, mut val: u32) {
    let mut digits = [0u8; 10];
    let mut i = digits.len();
    loop {
        i -= 1;
        digits[i] = b'0' + (val % 10) as u8;
        val /= 10;
        if val == 0 {
            break;
        }
    }
    if let Ok(s) = core::str::from_utf8(&digits[i..]) {
        let _ = out.write_str(s);
    }
}

fn write_i32(out: &mut dyn Write, val: i32) {
    if val < 0 {
        let _ = out.write_str("-");
        write_u32(out, val.wrapping_neg() as u32);
    } else {
        write_u32(out, val as u32);
    }
}

fn kv_u32(out: &mut dyn Write, key: &str, val: u32) {
    let _ = out.write_str(",\"");
    let _ = out.write_str(key);
    let _ = out.write_str("\":");
    write_u32(out, val);
}

fn kv_str(out: &mut dyn Write, key: &str, val: &str) {
    let _ = out.write_str(",\"");
    let _ = out.write_str(key);
    let _ = out.write_str("\":\"");
    write_json_escaped(out, val);
    let _ = out.write_str("\"");
}

/// Format `DiagnosticsMessage` JSON (`iot/devices/esp8266-001/diagnostics`).
pub fn build_diagnostics_json(out: &mut dyn Write, boot_id: &str, led_state: &str, rssi: i8) {
    let m = collect_metrics();
    let station = device::with_net(|n| Ok(n.station_status()))
        .unwrap_or_else(|_| WifiStationStatus::disconnected());
    let (page_visits, config_seq, sector_b, ota_status, last_ap_count) = try_with_iot_state(|st| {
        (
            st.page_visits,
            st.config.seq,
            st.config.active_sector_b,
            st.ota_status(),
            st.probe.last_ap_count,
        )
    })
    .unwrap_or((0, 0, false, "IDLE", -1));
    let effective_rssi = if station.connected {
        station.rssi
    } else {
        rssi
    };

    let _ = write!(
        out,
        "{{\"deviceId\":\"{}\",\"bootId\":\"{}\",\"targetModel\":\"{}\",\
         \"firmwareVersion\":\"{}\",\"firmwareTag\":\"{}\",\"buildTime\":\"{}\",\
         \"chipId\":\"0x{:06X}\",\"ip\":\"{}.{}.{}.{}\"",
        DEVICE_ID,
        boot_id,
        TARGET_MODEL,
        FIRMWARE_VERSION,
        FIRMWARE_TAG,
        BUILD_TIME,
        m.chip_id,
        station.ip[0],
        station.ip[1],
        station.ip[2],
        station.ip[3],
    );
    kv_str(out, "runtimeMode", m.runtime_mode);
    kv_u32(out, "cpuFreqMHz", m.cpu_mhz as u32);
    kv_str(out, "heapSource", m.heap_source);
    kv_u32(out, "heapTotal", m.heap_capacity as u32);
    kv_u32(out, "freeHeap", m.free_heap as u32);
    kv_u32(out, "minFreeHeap", m.min_free_heap as u32);
    kv_u32(out, "maxFreeBlockSize", m.max_free_block as u32);
    kv_u32(out, "heapFragmentation", m.heap_frag as u32);
    kv_u32(out, "heapAllocFailures", m.heap_alloc_failures);
    kv_u32(out, "kernelHeapTotal", m.kernel_heap_total as u32);
    kv_u32(out, "kernelHeapFree", m.kernel_heap_free as u32);
    kv_u32(out, "kernelActiveAllocs", m.kernel_active_allocs as u32);
    kv_u32(out, "activeTasks", m.active_tasks as u32);
    kv_u32(out, "maxTasks", m.max_tasks as u32);
    kv_u32(out, "taskStackBytes", m.task_stack_bytes as u32);
    kv_u32(out, "contextSwitches", m.context_switches);
    kv_u32(out, "activeTimers", m.active_timers as u32);
    kv_u32(out, "maxTimers", m.max_timers as u32);
    kv_u32(out, "watchdogFeeds", m.watchdog_feeds);
    kv_u32(out, "idleWaits", m.idle_waits);
    kv_u32(out, "onlineDevices", m.online_devices as u32);
    kv_u32(out, "mountedDevices", m.mounted_devices as u32);
    kv_u32(out, "flashSize", m.flash_size);
    kv_u32(out, "sketchSize", m.sketch_size);
    kv_u32(out, "freeSketchSpace", m.free_ota_space);
    kv_u32(out, "otaOffset", m.ota_offset);
    kv_str(out, "otaStatus", ota_status);
    kv_u32(out, "configSeq", config_seq);
    kv_str(out, "configSector", if sector_b { "B" } else { "A" });
    kv_str(out, "wifiSsid", station.ssid_str());
    kv_u32(out, "wifiChannel", station.channel as u32);
    let _ = out.write_str(",\"wifiScanCount\":");
    write_i32(out, last_ap_count);
    kv_u32(out, "pageVisits", page_visits);
    kv_u32(out, "uptimeMs", tick_count());
    let _ = write!(out, ",\"rssi\":{}", JsonRssi(effective_rssi));
    kv_str(out, "ledState", led_state);
    kv_str(out, "resetReason", m.reset_reason);
    let _ = out.write_str("}");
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
        JsonRssi(station.rssi),
        station.channel,
        total_found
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

    #[test]
    fn diagnostics_json_fits_within_fixed_mqtt_payload_buffer() {
        let _guard = crate::reset_test_state();
        let mut out = FixedStr::<PAYLOAD_BYTES>::new();
        build_diagnostics_json(&mut out, "boot-ffffffff", "SLOW_BLINK", -58);
        let json = out.as_str();
        assert!(json.starts_with("{\"deviceId\":\""));
        assert!(json.ends_with('}'));
        assert!(json.contains("\"runtimeMode\":\""));
        assert!(json.contains("\"heapSource\":\""));
        assert!(json.contains("\"minFreeHeap\":"));
        assert!(json.contains("\"kernelHeapTotal\":"));
        assert!(json.contains("\"contextSwitches\":"));
        assert!(out.as_bytes().len() < PAYLOAD_BYTES - 128);
    }
}
