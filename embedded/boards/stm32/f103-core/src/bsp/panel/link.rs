//! The dedicated UART endpoint owns the transport and publishes observations
//! to the display and console without holding protocol state across UI draws.
use super::{sample, vision::VisionBridge, IO};
use core::cell::RefCell;
use cortex_m::interrupt::{free, Mutex};
use gienah_kernel::{delay_ms, spawn, tick_count, KernelError};
use gienah_os::{cell::SyncCell, watchdog};
use gienah_service::{
    panel_link::{PanelEndpoint, PanelIo, PanelStatus, SampleHistory, UartStats},
    tft::monitor::{LinkEvent, LinkView},
};
use gienah_stm32f1_hal::PanelUart;

const STACK_BYTES: usize = 3072;

struct Transport(PanelUart);

impl PanelIo for Transport {
    fn read(&mut self, dst: &mut [u8]) -> usize {
        self.0.read(dst)
    }

    fn try_write(&mut self, frame: &[u8]) -> bool {
        self.0.try_write(frame)
    }

    fn stats(&self) -> UartStats {
        let s = self.0.stats();
        UartStats {
            rx_overflow: s.rx_overflow,
            rx_high_water: s.rx_high_water,
            rx_errors: s.rx_errors,
        }
    }
}

struct LinkTask {
    port: Transport,
    endpoint: PanelEndpoint,
    vision: VisionBridge,
    heartbeat: Option<watchdog::Client>,
    boot: u32,
}

#[derive(Clone, Copy, Default)]
struct Observation {
    panel: PanelStatus,
    uart: UartStats,
    boot: u32,
}

static TASK: SyncCell<Option<LinkTask>> = SyncCell::new(None);
// Separate zero-initialized storage keeps the ring off the 3 KiB task stack.
static HISTORY: SyncCell<SampleHistory> = SyncCell::new(SampleHistory::new());
static STATUS: Mutex<RefCell<Option<Observation>>> = Mutex::new(RefCell::new(None));

#[cfg(not(feature = "qemu"))]
const RX_READY: u32 = 1;
#[cfg(not(feature = "qemu"))]
const VISION_RX_READY: u32 = 2;
#[cfg(not(feature = "qemu"))]
static READER: Mutex<core::cell::Cell<Option<gienah_kernel::TaskId>>> =
    Mutex::new(core::cell::Cell::new(None));

#[cfg(not(feature = "qemu"))]
pub(in crate::bsp) fn rx_ready() {
    if let Some(task) = free(|cs| READER.borrow(cs).get()) {
        let _ = gienah_os::notification::notify_from_isr(task, RX_READY);
    }
}

#[cfg(not(feature = "qemu"))]
pub(in crate::bsp) fn vision_rx_ready() {
    if let Some(task) = free(|cs| READER.borrow(cs).get()) {
        let _ = gienah_os::notification::notify_from_isr(task, VISION_RX_READY);
    }
}

pub(super) fn start(
    port: PanelUart,
    #[cfg(not(feature = "qemu"))] vision_uart: gienah_stm32f1_hal::VisionUart,
    boot: u32,
) -> Result<(), KernelError> {
    let heartbeat = if cfg!(feature = "watchdog") {
        Some(watchdog::subscribe_named("panel_link", 1000)?)
    } else {
        None
    };
    TASK.try_with(|task| {
        if task.is_some() {
            return Err(KernelError::WouldBlock);
        }
        *task = Some(LinkTask {
            port: Transport(port),
            endpoint: PanelEndpoint::new(boot, sample, |v| IO.set_brightness(v).ok()),
            vision: VisionBridge::new(
                boot,
                #[cfg(not(feature = "qemu"))]
                vision_uart,
            ),
            heartbeat,
            boot,
        });
        Ok(())
    })
    .ok_or(KernelError::WouldBlock)??;
    spawn("panel_link", 3, STACK_BYTES, run, core::ptr::null_mut()).map(|_| ())
}

fn run(_: *mut ()) {
    #[cfg(not(feature = "qemu"))]
    free(|cs| READER.borrow(cs).set(gienah_kernel::current_task_id()));
    let mut published = tick_count().wrapping_sub(50);
    loop {
        let now = tick_count();
        TASK.try_with(|slot| {
            let Some(task) = slot else { return };
            task.vision.poll(now);
            HISTORY.try_with(|history| {
                task.endpoint
                    .poll_with_vision(now, &mut task.port, history, &mut task.vision);
            });
            if now.wrapping_sub(published) >= 50 {
                published = now;
                let observation = Observation {
                    panel: task.endpoint.status(now),
                    uart: task.port.stats(),
                    boot: task.boot,
                };
                // Copy only; no protocol operations under the critical section.
                free(|cs| *STATUS.borrow(cs).borrow_mut() = Some(observation));
            }
            if let Some(client) = &task.heartbeat {
                client.pulse();
            }
        });
        // LM3S uses a polled PL011. The USART3 ISR signals complete
        // frames, with a bounded maintenance interval for stale links.
        #[cfg(feature = "qemu")]
        delay_ms(2);
        #[cfg(not(feature = "qemu"))]
        if TASK.try_with(|slot| {
            slot.as_ref()
                .is_some_and(|t| t.port.0.rx_pending() || t.vision.rx_pending())
        }) == Some(true)
        {
            delay_ms(1);
        } else {
            let _ = gienah_os::notification::wait(
                RX_READY | VISION_RX_READY,
                gienah_kernel::Timeout::from_ms(12),
            );
        }
    }
}

fn status() -> Observation {
    free(|cs| STATUS.borrow(cs).borrow().unwrap_or_default())
}

pub(super) fn view() -> LinkView {
    let s = status().panel;
    let gateway = s.gateway;
    LinkView {
        online: s.online,
        wifi: gateway.map(|g| g.wifi),
        mqtt: gateway.map(|g| g.mqtt),
        rssi: gateway.and_then(signal_strength),
        rtt_ms: gateway.and_then(|g| g.rtt_ms),
        gateway_age_s: s
            .last_gateway_status_ms
            .map(|last| tick_count().wrapping_sub(last) / 1000),
        age_s: s
            .last_rx_ms
            .map(|last| tick_count().wrapping_sub(last) / 1000),
        rx_frames: s.rx_frames,
        tx_frames: s.tx_frames,
        rx_bytes: s.rx_bytes,
        tx_bytes: s.tx_bytes,
        crc_errors: s.crc_errors,
        format_errors: s.format_errors,
        rx_overflow: s.rx_overflow,
        duplicates: s.duplicates,
        applied: s.applied,
        stale: s.stale,
        retries: gateway.map(|g| g.retries),
        timeouts: gateway.map(|g| g.timeouts),
        recent: core::array::from_fn(|i| {
            s.recent[i].map(|e| LinkEvent {
                at_s: e.at_ms / 1000,
                seq: e.seq,
                kind: e.kind,
                value: e.value,
            })
        }),
    }
}

pub(super) fn command(args: &str, out: &mut dyn core::fmt::Write) {
    let observation = status();
    let s = observation.panel;
    match args {
        "" | "status" => {
            let _ = writeln!(
                out,
                "uart={} wifi={} mqtt={} session={} last_rx_ms={:?}",
                if s.online { "online" } else { "offline" },
                network(s.gateway.map(|g| g.wifi)),
                network(s.gateway.map(|g| g.mqtt)),
                s.session,
                s.last_rx_ms,
            );
            let _ = writeln!(
                out,
                "panel_boot=0x{:08X} rx_high_water={} rx_errors={}",
                observation.boot, observation.uart.rx_high_water, observation.uart.rx_errors
            );
            let _ = writeln!(
                out,
                "rx_frames={} tx_frames={} rx_bytes={} tx_bytes={} crc_errors={} format_errors={} rx_overflow={} duplicates={} applied={} stale={}",
                s.rx_frames, s.tx_frames, s.rx_bytes, s.tx_bytes, s.crc_errors,
                s.format_errors, s.rx_overflow, s.duplicates, s.applied, s.stale
            );
            let _ = writeln!(
                out,
                "gateway_status={} last_status_ms={:?} format_uart={} format_decode={} format_invalid={}",
                if s.gateway.is_some() {
                    "current"
                } else if s.online && s.last_gateway_status_ms.is_some() {
                    "stale"
                } else {
                    "unknown"
                },
                s.last_gateway_status_ms, s.uart_errors, s.decode_errors, s.invalid_frames
            );
            if let Some(g) = s.gateway {
                let _ = write!(
                    out,
                    "gateway medium={} rssi=",
                    if cfg!(feature = "qemu") {
                        "qemu-ethernet"
                    } else {
                        "wifi"
                    }
                );
                if let Some(rssi) = signal_strength(g) {
                    let _ = write!(out, "{rssi}");
                } else {
                    let _ = write!(out, "unknown");
                }
                let _ = writeln!(
                    out,
                    " rtt_ms={:?} retries={} timeouts={}",
                    g.rtt_ms, g.retries, g.timeouts
                );
            }
        }
        "events" => {
            for event in s.recent.iter().flatten() {
                let _ = writeln!(
                    out,
                    "id={} tick={} seq={} kind={} value={}",
                    event.id, event.at_ms, event.seq, event.kind, event.value
                );
            }
        }
        _ => {
            let _ = writeln!(out, "Usage: link [status|events]");
        }
    }
}

fn signal_strength(gateway: gienah_service::panel_link::GatewayStatus) -> Option<i8> {
    (!cfg!(feature = "qemu") && gateway.wifi && gateway.rssi != i8::MIN).then_some(gateway.rssi)
}

fn network(state: Option<bool>) -> &'static str {
    match state {
        Some(true) => "online",
        Some(false) => "offline",
        None => "unknown",
    }
}
