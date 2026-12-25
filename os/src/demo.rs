//! Chip-Agnostic Portable Multi-Tasking & Hot-Plug Adaptive Workload (`gienah_os::demo`).
//!
//! Automatically adapts at runtime to whatever expansion peripherals are attached:
//! - If a Display (`disp0`, e.g. SSD1306 OLED) is `Online`, live telemetry updates the screen!
//! - If no screen / Wi-Fi / BLE is attached, the OS skips them cleanly with zero errors.

use core::fmt::{self, Write};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::prelude::*;
use crate::{device, kinfo, shell, timer};

const EVT_PACKET_READY: u32 = 1 << 0;
const EVT_HEARTBEAT_1S: u32 = 1 << 1;

static TELEMETRY_QUEUE: Queue<u32, 8> = Queue::new();
static SYS_EVENTS: EventGroup = EventGroup::new(0);

static LED_TOGGLES: AtomicU32 = AtomicU32::new(0);
static PACKETS_HANDLED: AtomicU32 = AtomicU32::new(0);
static HEARTBEATS: AtomicU32 = AtomicU32::new(0);

struct FixedBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> FixedBuf<N> {
    const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> fmt::Write for FixedBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < N {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

fn producer_task(_arg: *mut ()) {
    let mut seq = 0u32;
    loop {
        delay_ms(250);
        seq = seq.wrapping_add(1);
        if TELEMETRY_QUEUE.send(seq, Timeout::from_ms(50)).is_ok() {
            SYS_EVENTS.set_bits(EVT_PACKET_READY);
        }
    }
}

fn consumer_task(_arg: *mut ()) {
    loop {
        if let Ok(bits) = SYS_EVENTS.wait_bits(
            EVT_PACKET_READY | EVT_HEARTBEAT_1S,
            EventWaitMode::Any,
            true,
            Timeout::Never,
        ) {
            if (bits & EVT_PACKET_READY) != 0 {
                while let Some(seq) = TELEMETRY_QUEUE.try_receive() {
                    PACKETS_HANDLED.store(seq, Ordering::Relaxed);
                }
            }
            if (bits & EVT_HEARTBEAT_1S) != 0 {
                let hb = HEARTBEATS.load(Ordering::Relaxed).wrapping_add(1);
                HEARTBEATS.store(hb, Ordering::Relaxed);

                // Adaptive Display Update: writes to `disp0` ONLY if an OLED screen is online!
                let mut line = FixedBuf::<22>::new();
                let _ = write!(
                    line,
                    "Up:{}s Pkt:{}",
                    hb,
                    PACKETS_HANDLED.load(Ordering::Relaxed)
                );
                let _ = device::with_display(|disp| disp.write_text(0, 2, line.as_str()));

                // Adaptive BLE Telemetry Broadcast: sends ONLY if BLE module is online & advertising/connected!
                let _ = device::with_bluetooth(|ble| {
                    if ble.state() != gienah_hal::BleState::Idle {
                        let _ = ble.send_data(line.as_str().as_bytes());
                    }
                    Ok(())
                });

                if hb % 5 == 0 {
                    let heap = SYSTEM_HEAP.stats();
                    kinfo!(
                        "up={}s | pkts={} | led={} | sw={} | heap_free={}/{}B",
                        hb,
                        PACKETS_HANDLED.load(Ordering::Relaxed),
                        LED_TOGGLES.load(Ordering::Relaxed),
                        context_switch_count(),
                        heap.free_bytes,
                        heap.total_bytes
                    );
                }
            }
        }
    }
}

fn heartbeat_timer_cb(_arg: *mut ()) {
    let _ = SYS_EVENTS.set_bits_from_isr(EVT_HEARTBEAT_1S);
}

fn cmd_stats(_args: &str, out: &mut dyn Write) {
    let _ = writeln!(
        out,
        "Workload: heartbeats={}s, packets={}, led_toggles={}",
        HEARTBEATS.load(Ordering::Relaxed),
        PACKETS_HANDLED.load(Ordering::Relaxed),
        LED_TOGGLES.load(Ordering::Relaxed)
    );
}

#[cfg(feature = "alloc")]
pub fn spawn_portable_suite<L>(mut led: L) -> Result<(), KernelError>
where
    L: Led + Send + 'static,
{
    // Probe all mounted hot-pluggable expansion slots before spawning tasks!
    let (disp_st, wifi_st, ble_st) = device::probe_all();
    kinfo!(
        "Peripheral discovery: disp0={} | wifi0={} | ble0={}",
        disp_st.as_str(),
        wifi_st.as_str(),
        ble_st.as_str()
    );

    spawn_closure("led_blinky", 6, 768, move || {
        led.turn_on();
        let mut last_wake = tick_count();
        loop {
            delay_until(&mut last_wake, 500);
            led.toggle();
            let n = LED_TOGGLES.load(Ordering::Relaxed).wrapping_add(1);
            LED_TOGGLES.store(n, Ordering::Relaxed);
        }
    })?;

    spawn("worker_rx", 5, 1152, consumer_task, ptr::null_mut())?;
    spawn("sensor_tx", 4, 768, producer_task, ptr::null_mut())?;
    shell::register_command("stats", "Show demo queue/event/LED counters", cmd_stats)?;
    #[cfg(target_arch = "xtensa")]
    let shell_stack = 2688usize;
    #[cfg(not(target_arch = "xtensa"))]
    let shell_stack = 1920usize;
    shell::spawn_shell_task(2, shell_stack)?;

    let tmr = timer::create(
        "hb_1s",
        1_000,
        TimerMode::Periodic,
        heartbeat_timer_cb,
        ptr::null_mut(),
    )?;
    timer::start(tmr)?;

    Ok(())
}
