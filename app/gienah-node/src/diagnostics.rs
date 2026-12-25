//! Hardware metrics and local self-test results shared by the device applications.

use core::fmt::Write;
use gienah_kernel::SYSTEM_HEAP;
use gienah_os_core::device;
use gienah_service::json::FixedStr;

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
