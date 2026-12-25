//! IoT Telemetry JSON Payloads & Hardware Self-Test (`diagnostics.h` & Spring Boot DTO Parity).

use core::fmt::Write;
use gienah_kernel::{tick_count, SYSTEM_HEAP};

use crate::config::{BUILD_TIME, DEVICE_ID, FIRMWARE_TAG, FIRMWARE_VERSION, TARGET_MODEL};
use crate::device;
use crate::json::{write_json_escaped, FixedStr};

pub struct HardwareMetrics {
    pub cpu_mhz: u16,
    pub heap_capacity: usize,
    pub free_heap: usize,
    pub max_free_block: usize,
    pub heap_frag: u8,
    pub flash_size: u32,
    pub sketch_size: u32,
    pub free_ota_space: u32,
    pub reset_reason: &'static str,
}

pub fn collect_metrics() -> HardwareMetrics {
    let heap = SYSTEM_HEAP.stats();
    let (flash_size, free_ota_space) = device::with_flash(|fl| {
        let (_, ota_cap) = fl.ota_region();
        Ok((fl.flash_capacity_bytes(), ota_cap))
    })
    .unwrap_or((0, 0));

    let (cpu_mhz, sketch_size, reset_reason) = device::with_sys_control(|s| {
        Ok((s.cpu_freq_mhz(), s.firmware_size_bytes(), s.reset_reason()))
    })
    .unwrap_or((0, 0, "Unknown"));

    HardwareMetrics {
        cpu_mhz,
        heap_capacity: heap.total_bytes,
        free_heap: heap.free_bytes,
        max_free_block: heap.max_free_block_bytes,
        heap_frag: heap.fragmentation_pct,
        flash_size,
        sketch_size,
        free_ota_space,
        reset_reason,
    }
}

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

/// Execute `SELF_TEST` diagnostic check (`diagnostics.h::runSelfTest`).
pub fn run_self_test(wifi_connected: bool, mqtt_connected: bool) -> (bool, FixedStr<160>) {
    let m = collect_metrics();
    let heap_ok =
        gienah_os_core::memory::headroom_ok(m.heap_capacity, m.free_heap, m.max_free_block);
    let sdk = gienah_os_core::memory::platform_heap();
    let sdk_ok = sdk.map_or(true, |p| {
        gienah_os_core::memory::headroom_ok(p.total as usize, p.free as usize, p.largest as usize)
    });
    let frag_ok = m.heap_frag <= 60;
    let flash_ok = !cfg!(feature = "ota") || m.free_ota_space >= 300_000;
    let broker_ok = !cfg!(feature = "mqtt") || mqtt_connected;
    let all_ok = wifi_connected && broker_ok && heap_ok && sdk_ok && frag_ok && flash_ok;

    let mut summary = FixedStr::<160>::new();
    let _ = write!(
        summary,
        "WiFi={},MQTT={},Heap={}B({}),Frag={}%({}),OTA_Flash={}B({})",
        if wifi_connected { "OK" } else { "FAIL" },
        if !cfg!(feature = "mqtt") {
            "DISABLED"
        } else if mqtt_connected {
            "OK"
        } else {
            "FAIL"
        },
        m.free_heap,
        if heap_ok { "OK" } else { "LOW" },
        m.heap_frag,
        if frag_ok { "OK" } else { "HIGH" },
        m.free_ota_space,
        if !cfg!(feature = "ota") {
            "DISABLED"
        } else if flash_ok {
            "OK"
        } else {
            "LOW"
        }
    );
    if let Some(p) = sdk {
        let _ = write!(
            summary,
            ",SDK={}B({})",
            p.free,
            if sdk_ok { "OK" } else { "LOW" }
        );
    }
    (all_ok, summary)
}
