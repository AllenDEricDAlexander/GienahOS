//! Observe one wheel's timer-polarity quadrature phases without changing TIM3/TIM4.
//! EXTI6/7 on this board are reserved solely for this diagnostic.

use core::cell::UnsafeCell;
use cortex_m::interrupt;
use gienah_balance::PhaseCounts;
use gienah_stm32f1_hal::stm32f1xx_hal::pac;

const AFIO_EXTICR2: usize = 0x4001_000c;
const EXTI_IMR: usize = 0x4001_0400;
const EXTI_EMR: usize = 0x4001_0404;
const EXTI_RTSR: usize = 0x4001_0408;
const EXTI_FTSR: usize = 0x4001_040c;
const EXTI_PR: usize = 0x4001_0414;
const GPIOA_IDR: usize = 0x4001_0808;
const GPIOB_IDR: usize = 0x4001_0c08;
const LINES: u32 = (1 << 6) | (1 << 7);
const ROUTE_MASK: u32 = 0xff << 8;
const MAX_IRQS_PER_STEP: u8 = 64;

struct Observer {
    idr: Option<usize>,
    counts: PhaseCounts,
    interrupts: u8,
}

impl Observer {
    const fn new() -> Self {
        Self {
            idr: None,
            counts: PhaseCounts::new(),
            interrupts: 0,
        }
    }

    // Each serviced interrupt samples A and B together. As with any EXTI
    // observer, multiple edges before service can coalesce into one sample.
    unsafe fn sample_edge(&mut self) {
        let Some(idr) = self.idr else {
            return;
        };
        if self.interrupts >= MAX_IRQS_PER_STEP {
            self.counts.overflow = true;
            self.idr = None;
            disable_lines();
            return;
        }
        self.interrupts += 1;
        self.counts.sample(read_ab(idr));
    }
}

struct ObserverCell(UnsafeCell<Observer>);
// The control task accesses the observer in short interrupt-masked sections.
// Only the EXTI9_5 handler accesses it outside those sections, and no other
// interrupt handler reads or writes it.
unsafe impl Sync for ObserverCell {}
static OBSERVER: ObserverCell = ObserverCell(UnsafeCell::new(Observer::new()));

#[inline]
unsafe fn read(address: usize) -> u32 {
    core::ptr::read_volatile(address as *const u32)
}

#[inline]
unsafe fn write(address: usize, value: u32) {
    core::ptr::write_volatile(address as *mut u32, value);
}

#[inline]
unsafe fn read_ab(idr: usize) -> u8 {
    // The official encoder setup inverts input 2 (CC2P). Preserve raw
    // A/B edge totals, but report phase order in the timer convention.
    (((read(idr) >> 6) & 3) as u8) ^ 2
}

unsafe fn disable_lines() {
    pac::NVIC::mask(pac::Interrupt::EXTI9_5);
    write(EXTI_IMR, read(EXTI_IMR) & !LINES);
    write(EXTI_EMR, read(EXTI_EMR) & !LINES);
    write(EXTI_RTSR, read(EXTI_RTSR) & !LINES);
    write(EXTI_FTSR, read(EXTI_FTSR) & !LINES);
    // PR is write-one-to-clear. Never disturb another EXTI line.
    write(EXTI_PR, LINES);
    pac::NVIC::unpend(pac::Interrupt::EXTI9_5);
}

/// Begin a single-wheel observation, after the BSP has configured the
/// encoder pins and enabled GPIO/AFIO clocks. M1 uses PA6/7, M2 PB6/7.
pub fn start(index: usize) {
    interrupt::free(|_| unsafe {
        disable_lines();
        let observer = &mut *OBSERVER.0.get();
        *observer = Observer::new();
        let (idr, route) = match index {
            0 => (GPIOA_IDR, 0),
            1 => (GPIOB_IDR, 0x11 << 8),
            _ => {
                observer.counts.overflow = true;
                return;
            }
        };

        write(AFIO_EXTICR2, (read(AFIO_EXTICR2) & !ROUTE_MASK) | route);
        write(EXTI_RTSR, read(EXTI_RTSR) | LINES);
        write(EXTI_FTSR, read(EXTI_FTSR) | LINES);
        write(EXTI_PR, LINES);
        pac::NVIC::unpend(pac::Interrupt::EXTI9_5);
        observer.idr = Some(idr);
        observer.counts.sample(read_ab(idr));
        write(EXTI_IMR, read(EXTI_IMR) | LINES);
        pac::NVIC::unmask(pac::Interrupt::EXTI9_5);
    });
}

/// Return cumulative counts and reset the per-5ms interrupt budget. An
/// overflow stays latched, with EXTI disabled until the next start().
pub fn snapshot() -> PhaseCounts {
    interrupt::free(|_| unsafe {
        let observer = &mut *OBSERVER.0.get();
        observer.interrupts = 0;
        observer.counts
    })
}

/// Stop observing and clear pending EXTI/NVIC requests. Include any pending
/// final sample that arrived before the diagnostic was stopped.
pub fn stop() -> PhaseCounts {
    interrupt::free(|_| unsafe {
        pac::NVIC::mask(pac::Interrupt::EXTI9_5);
        write(EXTI_IMR, read(EXTI_IMR) & !LINES);
        let observer = &mut *OBSERVER.0.get();
        if read(EXTI_PR) & LINES != 0 {
            observer.sample_edge();
        }
        disable_lines();
        observer.idr = None;
        observer.interrupts = 0;
        observer.counts
    })
}

/// Shared EXTI9_5 IRQ is exclusively owned by this board observer. Do not
/// block, loop over pending edges, or mask higher-priority motor protection.
pub fn on_interrupt() {
    unsafe {
        let pending = read(EXTI_PR) & LINES;
        if pending == 0 {
            return;
        }
        // Clear the observed pending bits first so a later transition can
        // pend a new interrupt. Read the two phases from one GPIO register.
        write(EXTI_PR, pending);
        (&mut *OBSERVER.0.get()).sample_edge();
    }
}
