//! NEC pulse decoder and Z400-specific inputs. The decoder is independent
//! of MMIO. Hardware adapters require exclusive pins/timers from callers.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NecFrame {
    pub address: u16,
    pub command: u8,
    pub extended: bool,
    pub repeat: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Idle,
    LeaderMark,
    LeaderSpace,
    BitMark,
    BitSpace,
    StopMark,
    RepeatMark,
}

pub struct NecDecoder {
    stage: Stage,
    last_edge: u32,
    word: u32,
    bits: u8,
    previous: Option<(NecFrame, u32)>,
}

impl Default for NecDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl NecDecoder {
    pub const fn new() -> Self {
        Self {
            stage: Stage::Idle,
            last_edge: 0,
            word: 0,
            bits: 0,
            previous: None,
        }
    }

    fn restart(&mut self, high: bool) {
        self.stage = if high { Stage::Idle } else { Stage::LeaderMark };
    }

    /// Call on edges and periodically during silence. The wrapping timestamp
    /// is in microseconds. Periodic expiry prevents stale repeat association.
    pub fn expire(&mut self, now_us: u32) {
        if self.stage != Stage::Idle && now_us.wrapping_sub(self.last_edge) > 15_000 {
            self.stage = Stage::Idle;
        }
        if self
            .previous
            .is_some_and(|(_, at)| now_us.wrapping_sub(at) > 180_000)
        {
            self.previous = None;
        }
    }

    /// Feed the new electrical level at every edge of an active-low,
    /// demodulated NEC signal. Validate leader, marks, stop and command XOR.
    /// Accept the standard 8-bit address/inverse or the 16-bit extended one.
    pub fn edge(&mut self, now_us: u32, high: bool) -> Option<NecFrame> {
        self.expire(now_us);
        let elapsed = now_us.wrapping_sub(self.last_edge);
        self.last_edge = now_us;
        let short_mark = (350..=850).contains(&elapsed);
        match self.stage {
            Stage::Idle => self.restart(high),
            Stage::LeaderMark if high && (7_500..=10_500).contains(&elapsed) => {
                self.stage = Stage::LeaderSpace;
            }
            Stage::LeaderSpace if !high && (3_300..=5_600).contains(&elapsed) => {
                self.word = 0;
                self.bits = 0;
                self.previous = None;
                self.stage = Stage::BitMark;
            }
            Stage::LeaderSpace if !high && (1_600..=2_900).contains(&elapsed) => {
                self.stage = Stage::RepeatMark;
            }
            Stage::BitMark if high && short_mark => self.stage = Stage::BitSpace,
            Stage::BitSpace if !high => {
                match elapsed {
                    250..=1_000 => {}
                    1_100..=2_350 => self.word |= 1u32 << self.bits,
                    _ => {
                        self.restart(high);
                        return None;
                    }
                }
                self.bits += 1;
                self.stage = if self.bits == 32 {
                    Stage::StopMark
                } else {
                    Stage::BitMark
                };
            }
            Stage::StopMark if high && short_mark => {
                self.stage = Stage::Idle;
                let [lo, hi, command, inverse] = self.word.to_le_bytes();
                if command != !inverse {
                    return None;
                }
                let extended = lo != !hi;
                let frame = NecFrame {
                    address: if extended {
                        u16::from_le_bytes([lo, hi])
                    } else {
                        u16::from(lo)
                    },
                    command,
                    extended,
                    repeat: false,
                };
                self.previous = Some((frame, now_us));
                return Some(frame);
            }
            Stage::RepeatMark if high && short_mark => {
                self.stage = Stage::Idle;
                if let Some((mut frame, _)) = self.previous {
                    self.previous = Some((frame, now_us));
                    frame.repeat = true;
                    return Some(frame);
                }
            }
            _ => self.restart(high),
        }
        None
    }
}

#[cfg(any(
    test,
    all(feature = "high", target_arch = "arm", not(feature = "qemu"))
))]
fn timer_timestamp(previous_us: u32, last_count: u16, count: u16) -> u32 {
    // TIM4's free-running counter has a 4 us tick and 16-bit wrap.
    previous_us.wrapping_add(u32::from(count.wrapping_sub(last_count)) * 4)
}

#[cfg(any(
    test,
    all(feature = "high", target_arch = "arm", not(feature = "qemu"))
))]
mod touch_filter {
    use gienah_hal::HalError;

    pub(super) struct TouchFilter {
        initial: [u32; 10],
        collected: usize,
        baseline: Option<u32>,
        last: Option<u32>,
        pressed: bool,
        pending: u8,
        cycles_per_us: u32,
    }

    impl TouchFilter {
        pub(super) const fn new(cycles_per_us: u32) -> Self {
            Self {
                initial: [0; 10],
                collected: 0,
                baseline: None,
                last: None,
                pressed: false,
                pending: 0,
                cycles_per_us,
            }
        }

        pub(super) fn diagnostics(&self) -> Option<(u32, u32)> {
            self.last.map(|raw| (raw, self.baseline.unwrap_or(0)))
        }

        pub(super) fn ready(&self) -> bool {
            self.baseline.is_some()
        }

        pub(super) fn interrupt(&mut self) {
            self.pending = 0;
        }

        pub(super) fn sample(&mut self, cycles: u32) -> Result<bool, HalError> {
            self.last = Some(cycles);
            if cycles < self.cycles_per_us || cycles >= self.cycles_per_us * 500 {
                self.pending = 0;
                return Err(HalError::ProtocolError);
            }
            let Some(baseline) = self.baseline else {
                self.initial[self.collected] = cycles;
                self.collected += 1;
                if self.collected < self.initial.len() {
                    return Err(HalError::Busy);
                }
                self.collected = 0;
                self.initial.sort_unstable();
                let middle = &self.initial[2..8];
                let mean = middle.iter().sum::<u32>() / 6;
                if mean >= self.cycles_per_us * 250
                    || middle[5] - middle[0] > (mean / 4).max(self.cycles_per_us * 2)
                {
                    return Err(HalError::ProtocolError);
                }
                self.baseline = Some(mean);
                return Ok(false);
            };
            if cycles > baseline.saturating_mul(10) {
                self.pending = 0;
                return Err(HalError::ProtocolError);
            }
            // With a finger held on the Z400 electrode the sampled RC time
            // oscillates on both sides of idle. Counting positive peaks as
            // separate presses can advance several pages on one contact.
            let deviation = cycles.abs_diff(baseline);
            let rise = (self.cycles_per_us * 3 / 2).max(baseline / 8);
            if self.pressed {
                // Re-arm only after a continuous 150 ms near idle (10 ms scans).
                self.pending = if deviation < rise / 2 {
                    self.pending + 1
                } else {
                    0
                };
                if self.pending >= 15 {
                    self.pressed = false;
                    self.pending = 0;
                }
            } else {
                // At least three of the last five scans must disagree with idle.
                self.pending = ((self.pending << 1) | u8::from(deviation > rise)) & 0x1f;
                if self.pending.count_ones() >= 3 {
                    self.pressed = true;
                    self.pending = 0;
                }
            }
            Ok(self.pressed)
        }
    }
}

#[cfg(all(feature = "high", target_arch = "arm", not(feature = "qemu")))]
mod hardware {
    use super::touch_filter::TouchFilter;
    use super::{timer_timestamp, NecDecoder, NecFrame};
    use crate::{
        config_crl_crh, reg_read, reg_write, stm32f1xx_hal::pac, GpioPort, Stm32Clock,
        Stm32GpioPin, RCC_APB1ENR, RCC_APB2ENR,
    };
    use core::cell::RefCell;
    use cortex_m::interrupt::{free, Mutex};
    use gienah_hal::HalError;

    const AFIO_EXTICR3: usize = 0x4001_0010;
    const EXTI_IMR: usize = 0x4001_0400;
    const EXTI_RTSR: usize = 0x4001_0408;
    const EXTI_FTSR: usize = 0x4001_040C;
    const EXTI_PR: usize = 0x4001_0414;
    const IR_LINE: u32 = 1 << 9;
    const GPIOB_IDR: usize = 0x4001_0C08;
    const GPIOA_IDR: usize = 0x4001_0808;
    const GPIOA_BSRR: usize = 0x4001_0810;
    const NVIC_IPR_BASE: usize = 0xE000_E400;
    const RCC_APB1RSTR: usize = 0x4002_1010;
    const TIM4: usize = 0x4000_0800;
    const TIM5: usize = 0x4000_0C00;
    const CR1: usize = 0x00;
    const DIER: usize = 0x0C;
    const SR: usize = 0x10;
    const EGR: usize = 0x14;
    const CCMR1: usize = 0x18;
    const CCER: usize = 0x20;
    const CNT: usize = 0x24;
    const PSC: usize = 0x28;
    const ARR: usize = 0x2C;
    const CCR2: usize = 0x38;
    const CEN: u32 = 1;
    const OPM: u32 = 1 << 3;
    const UIF: u32 = 1;
    const CC2IF: u32 = 1 << 2;
    const CC2OF: u32 = 1 << 10;
    const QUEUE_LEN: usize = 8;

    // Called only with this timer's resource lease and interrupts masked.
    unsafe fn reset_timer(enable_bit: u32) {
        reg_write(RCC_APB1ENR, reg_read(RCC_APB1ENR) | enable_bit);
        let _ = reg_read(RCC_APB1ENR);
        reg_write(RCC_APB1RSTR, reg_read(RCC_APB1RSTR) | enable_bit);
        reg_write(RCC_APB1RSTR, reg_read(RCC_APB1RSTR) & !enable_bit);
    }

    struct IrState {
        decoder: NecDecoder,
        last_count: u16,
        time_us: u32,
        queue: [Option<NecFrame>; QUEUE_LEN],
        head: usize,
        len: usize,
    }

    impl IrState {
        const fn new() -> Self {
            Self {
                decoder: NecDecoder::new(),
                last_count: 0,
                time_us: 0,
                queue: [None; QUEUE_LEN],
                head: 0,
                len: 0,
            }
        }

        fn timestamp(&mut self) -> u32 {
            let count = unsafe { reg_read(TIM4 + CNT) } as u16;
            // TIM4 ticks at 250 kHz. The task polls inside the 262 ms
            // hardware wrapping period, including during idle/sleep.
            self.time_us = timer_timestamp(self.time_us, self.last_count, count);
            self.last_count = count;
            self.time_us
        }

        fn push(&mut self, frame: NecFrame) {
            if self.len < QUEUE_LEN {
                self.queue[(self.head + self.len) % QUEUE_LEN] = Some(frame);
                self.len += 1;
            }
        }

        fn pop(&mut self) -> Option<NecFrame> {
            if self.len == 0 {
                return None;
            }
            let value = self.queue[self.head].take();
            self.head = (self.head + 1) % QUEUE_LEN;
            self.len -= 1;
            value
        }
    }

    static IR: Mutex<RefCell<Option<IrState>>> = Mutex::new(RefCell::new(None));

    pub struct IrReceiver {
        _private: (),
    }

    impl IrReceiver {
        /// # Safety
        /// Caller owns PB9, EXTI9_5 IRQ and TIM4 for this instance's lifetime.
        /// The board ISR must dispatch to `on_interrupt`.
        pub unsafe fn new(clock: Stm32Clock) -> Result<Self, HalError> {
            let timer_hz = clock.tim2_hz();
            if timer_hz < 250_000 || timer_hz % 250_000 != 0 {
                return Err(HalError::Unsupported);
            }
            free(|cs| {
                let mut slot = IR.borrow(cs).borrow_mut();
                if slot.is_some() {
                    return Err(HalError::Busy);
                }
                pac::NVIC::mask(pac::Interrupt::EXTI9_5);
                reg_write(EXTI_IMR, reg_read(EXTI_IMR) & !IR_LINE);
                reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | 1); // AFIO
                let _ = Stm32GpioPin::into_input(GpioPort::B, 9, true);
                reg_write(
                    AFIO_EXTICR3,
                    (reg_read(AFIO_EXTICR3) & !(0xf << 4)) | (1 << 4),
                );

                reset_timer(1 << 2); // TIM4
                reg_write(TIM4 + CR1, 0);
                reg_write(TIM4 + DIER, 0);
                reg_write(TIM4 + CCER, 0);
                reg_write(TIM4 + PSC, timer_hz / 250_000 - 1);
                reg_write(TIM4 + ARR, 0xffff);
                reg_write(TIM4 + EGR, 1);
                reg_write(TIM4 + SR, 0);
                reg_write(TIM4 + CNT, 0);
                reg_write(TIM4 + CR1, CEN);

                *slot = Some(IrState::new());
                reg_write(EXTI_RTSR, reg_read(EXTI_RTSR) | IR_LINE);
                reg_write(EXTI_FTSR, reg_read(EXTI_FTSR) | IR_LINE);
                reg_write(EXTI_PR, IR_LINE);
                pac::NVIC::unpend(pac::Interrupt::EXTI9_5);
                // USART1 retains priority 0 and SysTick/PendSV use the
                // lowest priority. The IR interrupt never calls the RTOS.
                core::ptr::write_volatile((NVIC_IPR_BASE + 23) as *mut u8, 0x80);
                reg_write(EXTI_IMR, reg_read(EXTI_IMR) | IR_LINE);
                pac::NVIC::unmask(pac::Interrupt::EXTI9_5);
                Ok(Self { _private: () })
            })
        }

        pub fn on_interrupt() {
            unsafe {
                if reg_read(EXTI_PR) & IR_LINE == 0 {
                    return;
                }
                reg_write(EXTI_PR, IR_LINE);
            }
            free(|cs| {
                if let Some(state) = IR.borrow(cs).borrow_mut().as_mut() {
                    let now_us = state.timestamp();
                    let high = unsafe { reg_read(GPIOB_IDR) } & IR_LINE != 0;
                    if let Some(frame) = state.decoder.edge(now_us, high) {
                        state.push(frame);
                    }
                }
            });
        }

        /// Poll every 10–20 ms to expire partial frames/repeats and drain
        /// decoded events. The queue owns values, never user pointers.
        pub fn poll(&mut self) -> Option<NecFrame> {
            free(|cs| {
                let mut slot = IR.borrow(cs).borrow_mut();
                let state = slot.as_mut()?;
                let now_us = state.timestamp();
                state.decoder.expire(now_us);
                state.pop()
            })
        }

        /// A consumer that was suspended longer than the repeat window must
        /// discard queued commands and resynchronize the free-running timer.
        pub fn discard_pending(&mut self) {
            free(|cs| {
                if let Some(state) = IR.borrow(cs).borrow_mut().as_mut() {
                    *state = IrState::new();
                    state.last_count = unsafe { reg_read(TIM4 + CNT) } as u16;
                }
            });
        }
    }

    impl Drop for IrReceiver {
        fn drop(&mut self) {
            free(|cs| unsafe {
                pac::NVIC::mask(pac::Interrupt::EXTI9_5);
                reg_write(EXTI_IMR, reg_read(EXTI_IMR) & !IR_LINE);
                reg_write(EXTI_RTSR, reg_read(EXTI_RTSR) & !IR_LINE);
                reg_write(EXTI_FTSR, reg_read(EXTI_FTSR) & !IR_LINE);
                reg_write(EXTI_PR, IR_LINE);
                pac::NVIC::unpend(pac::Interrupt::EXTI9_5);
                reg_write(TIM4 + CR1, 0);
                *IR.borrow(cs).borrow_mut() = None;
            });
        }
    }

    /// J8's P_TOUCH jumper must be selected before constructing this
    /// adapter. PA1 is floated except for brief open-drain discharge pulses.
    pub struct CapacitiveKey {
        discharge_cycles: u32,
        filter: TouchFilter,
        failures: u8,
    }

    impl CapacitiveKey {
        /// # Safety
        /// Caller owns PA1 and TIM5, and confirms J8 connects PA1 to the
        /// passive electrode/pull-up circuit instead of another output.
        pub unsafe fn new(clock: Stm32Clock) -> Result<Self, HalError> {
            let timer_hz = clock.tim2_hz();
            let cycles_per_us = timer_hz / 1_000_000;
            if !(1..=72).contains(&cycles_per_us) || timer_hz % 1_000_000 != 0 {
                return Err(HalError::Unsupported);
            }
            free(|_| {
                config_crl_crh(GpioPort::A, 1, 0b0100); // floating input
                reset_timer(1 << 3); // TIM5
                reg_write(TIM5 + CR1, 0);
                reg_write(TIM5 + DIER, 0);
                reg_write(TIM5 + CCER, 0);
                reg_write(TIM5 + PSC, 0);
                reg_write(TIM5 + ARR, cycles_per_us * 500 - 1);
                reg_write(TIM5 + EGR, 1);
                reg_write(TIM5 + SR, 0);
                reg_write(TIM5 + CCMR1, 1 << 8); // TI2 mapped to CC2 input
                reg_write(TIM5 + CCER, 1 << 4); // CC2 rising edge enabled
            });
            Ok(Self {
                discharge_cycles: (clock.sysclk_hz / 1_000_000) * 10,
                filter: TouchFilter::new(cycles_per_us),
                failures: 0,
            })
        }

        fn capture(&mut self) -> Result<u32, HalError> {
            unsafe {
                // Keep the discharge pulse and release sequence bounded even
                // if preempted. Ten microseconds discharges the passive pad;
                // hardware edge capture then measures with interrupts on.
                free(|_| {
                    reg_write(GPIOA_BSRR, 1 << 17); // preload output low
                    config_crl_crh(GpioPort::A, 1, 0b0110); // open-drain only
                    cortex_m::asm::delay((self.discharge_cycles / 5).max(1));
                    if reg_read(GPIOA_IDR) & (1 << 1) != 0 {
                        config_crl_crh(GpioPort::A, 1, 0b0100);
                        return Err(HalError::ProtocolError);
                    }
                    cortex_m::asm::delay(self.discharge_cycles);
                    reg_write(TIM5 + CNT, 0);
                    reg_write(TIM5 + SR, 0);
                    reg_write(TIM5 + CR1, OPM | CEN);
                    config_crl_crh(GpioPort::A, 1, 0b0100); // external pull-up
                    Ok(())
                })?;
                let mut result = Err(HalError::Timeout);
                for _ in 0..50_000 {
                    let status = reg_read(TIM5 + SR);
                    if status & CC2OF != 0 {
                        break;
                    }
                    if status & CC2IF != 0 {
                        // One-pulse mode prevents wrap after timeout, so an
                        // edge captured before preemption can still be read.
                        let count = reg_read(TIM5 + CCR2);
                        if count != 0 {
                            result = Ok(count);
                        }
                        break;
                    }
                    if status & UIF != 0 {
                        break;
                    }
                }
                reg_write(TIM5 + CR1, 0);
                result
            }
        }

        pub fn read(&mut self) -> Result<bool, HalError> {
            // An invalid jumper/baseline cannot cause indefinite discharge
            // attempts. Re-enter touch mode explicitly to retry calibration.
            if self.failures >= 3 {
                return Err(HalError::ProtocolError);
            }
            let result = self.capture().and_then(|cycles| self.filter.sample(cycles));
            if matches!(result, Ok(_) | Err(HalError::Busy)) {
                self.failures = 0;
            } else {
                self.filter.interrupt();
                self.failures = if self.filter.ready() {
                    self.failures + 1
                } else {
                    3
                };
            }
            result
        }

        pub fn diagnostics(&self) -> Option<(u32, u32)> {
            self.filter.diagnostics()
        }
    }

    impl Drop for CapacitiveKey {
        fn drop(&mut self) {
            free(|_| unsafe {
                reg_write(TIM5 + CR1, 0);
                reg_write(TIM5 + CCER, 0);
                config_crl_crh(GpioPort::A, 1, 0b0100);
            });
        }
    }
}

#[cfg(all(feature = "high", target_arch = "arm", not(feature = "qemu")))]
pub use hardware::{CapacitiveKey, IrReceiver};

#[cfg(test)]
mod tests {
    use super::*;
    use gienah_hal::HalError;

    fn advance(
        decoder: &mut NecDecoder,
        now: &mut u32,
        delta: u32,
        high: bool,
    ) -> Option<NecFrame> {
        *now = now.wrapping_add(delta);
        decoder.edge(*now, high)
    }

    fn send(decoder: &mut NecDecoder, now: &mut u32, data: [u8; 4]) -> Option<NecFrame> {
        assert!(advance(decoder, now, 40_000, false).is_none());
        assert!(advance(decoder, now, 9_000, true).is_none());
        assert!(advance(decoder, now, 4_500, false).is_none());
        for byte in data {
            for bit in 0..8 {
                assert!(advance(decoder, now, 560, true).is_none());
                let space = if byte & (1 << bit) == 0 { 560 } else { 1_690 };
                assert!(advance(decoder, now, space, false).is_none());
            }
        }
        advance(decoder, now, 560, true)
    }

    fn repeat(decoder: &mut NecDecoder, now: &mut u32) -> Option<NecFrame> {
        assert!(advance(decoder, now, 40_000, false).is_none());
        assert!(advance(decoder, now, 9_000, true).is_none());
        assert!(advance(decoder, now, 2_250, false).is_none());
        advance(decoder, now, 560, true)
    }

    #[test]
    fn standard_extended_and_repeat_frames_across_timestamp_wrap() {
        let mut decoder = NecDecoder::new();
        let mut now = u32::MAX - 50_000;
        let frame = NecFrame {
            address: 0x12,
            command: 0x45,
            extended: false,
            repeat: false,
        };
        assert_eq!(
            send(&mut decoder, &mut now, [0x12, 0xed, 0x45, 0xba]),
            Some(frame)
        );
        assert_eq!(
            repeat(&mut decoder, &mut now),
            Some(NecFrame {
                repeat: true,
                ..frame
            })
        );
        let frame = NecFrame {
            address: 0x3212,
            extended: true,
            ..frame
        };
        assert_eq!(
            send(&mut decoder, &mut now, [0x12, 0x32, 0x45, 0xba]),
            Some(frame)
        );
        assert_eq!(
            repeat(&mut decoder, &mut now),
            Some(NecFrame {
                repeat: true,
                ..frame
            })
        );
    }

    #[test]
    fn hardware_counter_and_extended_microsecond_timestamp_wrap() {
        assert_eq!(timer_timestamp(1000, 65_530, 4), 1040);
        assert_eq!(timer_timestamp(u32::MAX - 7, 65_534, 0), 0);
    }

    #[test]
    fn corrupt_frames_and_stale_repeats_are_discarded_then_recover() {
        let mut decoder = NecDecoder::new();
        let mut now = 0;
        assert!(repeat(&mut decoder, &mut now).is_none());
        assert!(send(&mut decoder, &mut now, [0, 0xff, 0x45, 0]).is_none());
        assert!(repeat(&mut decoder, &mut now).is_none());
        assert!(send(&mut decoder, &mut now, [0, 0xff, 0x45, 0xba]).is_some());
        now += 200_000;
        decoder.expire(now);
        assert!(repeat(&mut decoder, &mut now).is_none());
        assert!(advance(&mut decoder, &mut now, 100_000, false).is_none());
        assert!(advance(&mut decoder, &mut now, 100, true).is_none());
        assert!(send(&mut decoder, &mut now, [0, 0xff, 0x45, 0xba]).is_some());
    }

    #[test]
    fn touch_baseline_debounce_and_bounds() {
        let mut filter = touch_filter::TouchFilter::new(72);
        assert!(!filter.ready());
        for _ in 0..9 {
            assert_eq!(filter.sample(720), Err(HalError::Busy));
            assert_eq!(filter.diagnostics(), Some((720, 0)));
        }
        assert_eq!(filter.sample(720), Ok(false));
        assert!(filter.ready());
        assert_eq!(filter.diagnostics(), Some((720, 720)));
        assert_eq!(filter.sample(960), Ok(false));
        assert_eq!(filter.sample(960), Ok(false));
        filter.interrupt();
        assert_eq!(filter.sample(960), Ok(false));
        assert_eq!(filter.sample(960), Ok(false));
        assert_eq!(filter.sample(960), Ok(true));
        for _ in 0..14 {
            assert_eq!(filter.sample(720), Ok(true));
        }
        assert_eq!(filter.sample(720), Ok(false));
        assert_eq!(filter.sample(0), Err(HalError::ProtocolError));
        assert_eq!(filter.sample(36_000), Err(HalError::ProtocolError));
    }

    #[test]
    fn one_event_per_contact_even_when_charge_crosses_idle_repeatedly() {
        let mut filter = touch_filter::TouchFilter::new(72);
        for _ in 0..10 {
            let _ = filter.sample(1303);
        }
        let mut events = 0;
        let mut last = false;
        // Minima, maxima and near-idle values observed during a held touch.
        for _ in 0..3 {
            for n in 0..10 {
                for cycles in [1303, 806, 780, 2235, 1504, 892, 2017, 1244, 1303] {
                    let active = filter.sample(cycles).unwrap();
                    events += u32::from(active && !last);
                    last = active;
                }
                if n % 3 == 0 {
                    for _ in 0..9 {
                        assert_eq!(filter.sample(1301), Ok(true));
                    }
                }
            }
            for _ in 0..20 {
                last = filter.sample(1305).unwrap();
            }
            assert!(!last);
        }
        assert_eq!(events, 3);
    }

    #[test]
    fn touch_rejects_unstable_baseline() {
        let mut filter = touch_filter::TouchFilter::new(72);
        for n in 0..9 {
            assert_eq!(
                filter.sample(if n % 2 == 0 { 100 } else { 4000 }),
                Err(HalError::Busy)
            );
        }
        assert_eq!(filter.sample(4000), Err(HalError::ProtocolError));
        assert!(!filter.ready());
    }
}
