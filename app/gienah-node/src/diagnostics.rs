//! Hardware metrics and local self-test results shared by the device applications.

use core::fmt::Write;
use gienah_hal::PlugState;
use gienah_kernel::{config::MAX_TIMERS, context_switch_count, task_resource_stats, SYSTEM_HEAP};
use gienah_os_core::{device, power, timer, watchdog};
use gienah_service::json::FixedStr;

/// The UART uses a signed byte. Keep its "no radio" marker out of HTTP,
/// MQTT and graphs, where a negative number is a real measurement.
#[cfg(any(feature = "web", feature = "mqtt"))]
pub(crate) struct JsonRssi(pub i8);

#[cfg(any(feature = "web", feature = "mqtt"))]
impl core::fmt::Display for JsonRssi {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.0 == i8::MIN {
            out.write_str("null")
        } else {
            self.0.fmt(out)
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HardwareMetrics {
    pub chip_id: u32,
    pub cpu_mhz: u16,
    pub runtime_mode: &'static str,
    pub heap_source: &'static str,
    pub heap_capacity: usize,
    pub free_heap: usize,
    pub min_free_heap: usize,
    pub max_free_block: usize,
    pub heap_frag: u8,
    pub heap_alloc_failures: u32,
    pub kernel_heap_total: usize,
    pub kernel_heap_free: usize,
    pub kernel_max_free_block: usize,
    pub kernel_active_allocs: usize,
    pub active_tasks: u8,
    pub max_tasks: u8,
    pub task_stack_bytes: usize,
    pub context_switches: u32,
    pub active_timers: u8,
    pub max_timers: u8,
    pub watchdog_feeds: u32,
    pub idle_waits: u32,
    pub online_devices: u8,
    pub mounted_devices: u8,
    pub flash_size: u32,
    pub sketch_size: u32,
    pub ota_offset: u32,
    pub free_ota_space: u32,
    pub reset_reason: &'static str,
}

#[inline]
pub fn heap_fragmentation_pct(free: u32, largest: u32) -> u8 {
    if free == 0 || largest >= free {
        0
    } else {
        let ratio = ((largest as u64) * 100) / (free as u64);
        (100u64.saturating_sub(ratio)).min(100) as u8
    }
}

pub fn collect_metrics() -> HardwareMetrics {
    let kdiag = SYSTEM_HEAP.diagnostics();
    let kheap = kdiag.stats;
    let (flash_size, ota_offset, free_ota_space) = device::with_flash(|fl| {
        let (ota_off, ota_cap) = fl.ota_region();
        Ok((fl.flash_capacity_bytes(), ota_off, ota_cap))
    })
    .unwrap_or((0, 0, 0));

    let (chip_id, cpu_mhz, sketch_size, reset_reason, platform_heap) =
        device::with_sys_control(|s| {
            Ok((
                s.chip_id(),
                s.cpu_freq_mhz(),
                s.firmware_size_bytes(),
                s.reset_reason(),
                s.platform_heap(),
            ))
        })
        .unwrap_or((0, 0, 0, "Unknown", None));

    let (
        heap_source,
        heap_capacity,
        free_heap,
        min_free_heap,
        max_free_block,
        heap_frag,
        heap_alloc_failures,
    ) = match platform_heap {
        Some(p) if p.total > 0 => (
            "sdk-dram",
            p.total as usize,
            p.free as usize,
            p.minimum_free as usize,
            p.largest as usize,
            heap_fragmentation_pct(p.free, p.largest),
            p.failures,
        ),
        _ => (
            "rtos-arena",
            kheap.total_bytes,
            kheap.free_bytes,
            kheap.min_ever_free_bytes,
            kheap.max_free_block_bytes,
            kheap.fragmentation_pct,
            kdiag.failed_allocations as u32,
        ),
    };

    let tasks = task_resource_stats();
    // This counter belongs to the native Idle task. The Wi-Fi SDK owns
    // its watchdog and has no native heartbeat table to sample.
    let watchdog_feeds = if cfg!(feature = "sdk-hosted") {
        0
    } else {
        watchdog::status().feeds
    };
    let mut mounted_devices = 0u8;
    let mut online_devices = 0u8;
    for idx in 0..device::DEVICE_SLOT_COUNT {
        if let Some(desc) = device::device_by_index(idx) {
            mounted_devices = mounted_devices.saturating_add(1);
            if desc.state == PlugState::Online {
                online_devices = online_devices.saturating_add(1);
            }
        }
    }

    HardwareMetrics {
        chip_id,
        cpu_mhz,
        runtime_mode: if cfg!(feature = "sdk-hosted") {
            "sdk"
        } else if cfg!(feature = "panel-link") {
            "rtos/qemu"
        } else {
            "rtos"
        },
        heap_source,
        heap_capacity,
        free_heap,
        min_free_heap,
        max_free_block,
        heap_frag,
        heap_alloc_failures,
        kernel_heap_total: kheap.total_bytes,
        kernel_heap_free: kheap.free_bytes,
        kernel_max_free_block: kheap.max_free_block_bytes,
        kernel_active_allocs: kheap.active_allocations,
        active_tasks: tasks.active_tasks as u8,
        max_tasks: tasks.max_tasks as u8,
        task_stack_bytes: tasks
            .static_stack_bytes
            .saturating_add(tasks.dynamic_stack_bytes),
        context_switches: context_switch_count(),
        active_timers: timer::active_count() as u8,
        max_timers: MAX_TIMERS as u8,
        watchdog_feeds,
        idle_waits: power::idle_waits(),
        online_devices,
        mounted_devices,
        flash_size,
        sketch_size,
        ota_offset,
        free_ota_space,
        reset_reason,
    }
}

/// Execute `SELF_TEST` diagnostic check (`diagnostics.h::runSelfTest`).
pub fn run_self_test(wifi_connected: bool, mqtt_connected: bool) -> (bool, FixedStr<160>) {
    let m = collect_metrics();
    let heap_ok =
        gienah_os_core::memory::headroom_ok(m.heap_capacity, m.free_heap, m.max_free_block);
    let kernel_ok = gienah_os_core::memory::headroom_ok(
        m.kernel_heap_total,
        m.kernel_heap_free,
        m.kernel_max_free_block,
    );
    let frag_ok = m.heap_frag <= 60;
    let flash_ok = !cfg!(feature = "ota") || m.free_ota_space >= 300_000;
    let broker_ok = !cfg!(feature = "mqtt") || mqtt_connected;
    let all_ok = wifi_connected && broker_ok && heap_ok && kernel_ok && frag_ok && flash_ok;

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
    if m.heap_source == "sdk-dram" {
        let _ = write!(
            summary,
            ",KHeap={}B({})",
            m.kernel_heap_free,
            if kernel_ok { "OK" } else { "LOW" }
        );
    }
    (all_ok, summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmentation_percentage_matches_kernel_heap_formula() {
        assert_eq!(heap_fragmentation_pct(0, 0), 0);
        assert_eq!(heap_fragmentation_pct(35_840, 35_840), 0);
        assert_eq!(heap_fragmentation_pct(35_840, 36_000), 0);
        assert_eq!(heap_fragmentation_pct(34_600, 34_100), 2);
        assert_eq!(heap_fragmentation_pct(10_000, 5_000), 50);
    }
}
