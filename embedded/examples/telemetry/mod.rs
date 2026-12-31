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
pub fn spawn_portable_suite<L>(led: L) -> Result<(), KernelError>
where
    L: Led + Send + 'static,
{
    // The product effect service is the sole owner of the LED when enabled.
    #[cfg(feature = "iot-base")]
    let _ = led;
    #[cfg(not(feature = "iot-base"))]
    {
        const LED_STACK: usize = if cfg!(target_arch = "riscv64") {
            1536
        } else {
            768
        };
        let mut led = led;
        spawn_closure("led_blinky", 6, LED_STACK, move || {
            led.turn_on();
            let mut last_wake = tick_count();
            loop {
                delay_until(&mut last_wake, 500);
                led.toggle();
                let n = LED_TOGGLES.load(Ordering::Relaxed).wrapping_add(1);
                LED_TOGGLES.store(n, Ordering::Relaxed);
            }
        })?;
    }

    // 64-bit RV64GC and Xtensa LX106 display/logging paths need wider stacks than Thumb.
    let worker_bytes = if cfg!(target_arch = "riscv64") {
        2560
    } else if cfg!(target_arch = "xtensa") {
        1408
    } else {
        1152
    };
    spawn("worker_rx", 5, worker_bytes, consumer_task, ptr::null_mut())?;
    const SENSOR_STACK: usize = if cfg!(target_arch = "riscv64") {
        1536
    } else {
        768
    };
    spawn("sensor_tx", 4, SENSOR_STACK, producer_task, ptr::null_mut())?;
    shell::register_command("stats", "Show demo queue/event/LED counters", cmd_stats)?;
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
