//! YB-BST01 wiring and motor safety boundary. Both TB6612 bridges share
//! TIM2. The two quadrature encoders use TIM3/TIM4 in free-running mode.
//! TIM1's independent one-shot disconnects both bridges if an active
//! control loop fails to refresh its output in time.

use core::sync::atomic::{AtomicBool, Ordering};
use cortex_m::peripheral::DWT;
use gienah_stm32f1_hal::stm32f1xx_hal::pac;

#[path = "motor_output.rs"]
mod output_map;
use output_map::{
    MotorOutput, DIRECTION_GPIO_CONFIG, DIRECTION_MASK, M1_CCR as CCR4, M2_CCR as CCR3, PWM_ARR,
    PWM_ENABLE, PWM_GPIO_CONFIG, PWM_MASK, PWM_PERIOD,
};

const RCC_APB1ENR: usize = 0x4002_101c;
const RCC_APB2ENR: usize = 0x4002_1018;
const RCC_APB1RSTR: usize = 0x4002_1010;
const RCC_APB2RSTR: usize = 0x4002_100c;
const AFIO_MAPR: usize = 0x4001_0004;
const GPIOA: usize = 0x4001_0800;
const GPIOB: usize = 0x4001_0c00;
const TIM1: usize = 0x4001_2c00;
const TIM2: usize = 0x4000_0000;
const TIM3: usize = 0x4000_0400;
const TIM4: usize = 0x4000_0800;
const CR1: usize = 0;
const SMCR: usize = 8;
const DIER: usize = 0x0c;
const SR: usize = 0x10;
const EGR: usize = 0x14;
const CCMR1: usize = 0x18;
const CCMR2: usize = 0x1c;
const CCER: usize = 0x20;
const CNT: usize = 0x24;
const PSC: usize = 0x28;
const ARR: usize = 0x2c;
const OPM: u32 = 1 << 3;
// URS excludes software-generated updates (EGR.UG) from the timeout source.
// OPM leaves CEN clear after the counter expires, with UIF still pending.
const DEADLINE_MODE: u32 = OPM | (1 << 2);
const UIE: u32 = 1;
const UIF: u32 = 1;
const DEADLINE_US: u32 = 12_000;

static TRIPPED: AtomicBool = AtomicBool::new(false);

#[inline]
unsafe fn read(reg: usize) -> u32 {
    core::ptr::read_volatile(reg as *const u32)
}

#[inline]
unsafe fn write(reg: usize, value: u32) {
    core::ptr::write_volatile(reg as *mut u32, value);
}

unsafe fn set_motor_pin_modes(pwm_config: u32, direction_config: u32) {
    // Mask off only our GPIO configuration nibbles. Normal PWM/direction
    // outputs match the factory's 50 MHz slew setting.
    write(GPIOA, (read(GPIOA) & !0xff00) | pwm_config);
    write(
        GPIOB + 4,
        (read(GPIOB + 4) & 0x0000_ffff) | direction_config,
    );
}

unsafe fn enable_clocks() {
    write(
        RCC_APB2ENR,
        read(RCC_APB2ENR) | (1 << 2) | (1 << 3) | (1 << 11),
    );
    write(RCC_APB1ENR, read(RCC_APB1ENR) | 7);
    let _ = read(RCC_APB2ENR);
    let _ = read(RCC_APB1ENR);
}

unsafe fn hard_disable() {
    // Disable the timer outputs *before* reconfiguring the GPIO.
    write(TIM2 + CCER, 0);
    write(TIM2 + CR1, 0);
    write(TIM2 + CCR3, 0);
    write(TIM2 + CCR4, 0);
    write(GPIOA + 0x10, PWM_MASK << 16);
    write(GPIOB + 0x10, DIRECTION_MASK << 16);
    set_motor_pin_modes(0x2200, 0x2222_0000);
    write(TIM1 + DIER, 0);
    write(TIM1 + CR1, 0);
    write(TIM1 + SR, 0);
}

/// First board operation, before clock setup or resource registration.
pub fn early_stop() {
    cortex_m::interrupt::free(|_| unsafe {
        enable_clocks();
        hard_disable();
    });
}

/// Exception/stack-overflow path. No locks, logs or allocation. It is safe
/// even before initialization because it enables the relevant clock gates.
/// The latch is permanent until a CPU reset.
pub fn emergency_stop() {
    cortex_m::interrupt::free(|_| unsafe {
        TRIPPED.store(true, Ordering::Relaxed);
        enable_clocks();
        hard_disable();
    });
}

/// If the scheduler stops updating a nonzero motor output, this interrupt
/// makes both outputs physically low without consulting the RTOS.
pub fn deadline_interrupt() {
    // A disabled one-shot has no authority to trip. Never clear an armed
    // timer's status here: the update can coincide with exception entry.
    if unsafe { read(TIM1 + DIER) & UIE != 0 && read(TIM1 + SR) & UIF != 0 } {
        emergency_stop();
    }
}

pub fn tripped() -> bool {
    TRIPPED.load(Ordering::Relaxed)
}

pub struct MotorPair {
    _pwm: pac::TIM2,
    _deadline: pac::TIM1,
    direction: [i8; 2],
    deadline_armed: bool,
}

impl MotorPair {
    pub fn init(pwm: pac::TIM2, deadline: pac::TIM1, timer1_hz: u32) -> (Self, bool) {
        // SAFETY: exclusive PAC tokens and pin reservations. Initialization
        // occurs before any task drives a peripheral.
        let deadline_ok = unsafe {
            enable_clocks();
            hard_disable();
            write(RCC_APB1RSTR, read(RCC_APB1RSTR) | 1);
            write(RCC_APB1RSTR, read(RCC_APB1RSTR) & !1);
            write(RCC_APB2RSTR, read(RCC_APB2RSTR) | (1 << 11));
            write(RCC_APB2RSTR, read(RCC_APB2RSTR) & !(1 << 11));
            // 72 kHz PWM (72 MHz / 1000), matching official 0327 motor.c.
            write(TIM2 + PSC, 0);
            write(TIM2 + ARR, PWM_ARR);
            write(TIM2 + CCMR2, 0x6868);
            write(TIM2 + CCR3, 0);
            write(TIM2 + CCR4, 0);
            write(TIM2 + EGR, 1);
            // Exercise the 1 MHz one-shot before routing any PWM to the
            // bridge. No output or update interrupt is enabled here.
            write(TIM1 + CR1, DEADLINE_MODE);
            write(TIM1 + PSC, timer1_hz / 1_000_000 - 1);
            write(TIM1 + ARR, DEADLINE_US - 1);
            write(TIM1 + EGR, 1);
            // Observe the *settled* update instead of racing UG with an
            // immediate SR clear. It must not look like a real expiry.
            cortex_m::asm::delay(720);
            let idle_clean = read(TIM1 + SR) & UIF == 0;
            let start = DWT::cycle_count();
            write(TIM1 + CR1, DEADLINE_MODE | 1);
            // The CPU and TIM1 both run at 72 MHz on this board. Bound
            // the loop independently in case either counter is broken.
            let mut expired = false;
            for _ in 0..200_000 {
                let elapsed = DWT::cycle_count().wrapping_sub(start);
                if elapsed > 72 * (DEADLINE_US + 500) {
                    break;
                }
                if read(TIM1 + SR) & UIF != 0 {
                    expired = elapsed >= 72 * (DEADLINE_US - 500) && read(TIM1 + CR1) & 1 == 0;
                    break;
                }
            }
            write(TIM1 + CR1, DEADLINE_MODE);
            write(TIM1 + CNT, 0);
            write(TIM1 + SR, 0);
            pac::NVIC::unpend(pac::Interrupt::TIM1_UP);
            let ok = idle_clean && expired && timer1_hz == 72_000_000;
            if ok {
                pac::NVIC::unmask(pac::Interrupt::TIM1_UP);
                write(TIM2 + CCER, PWM_ENABLE);
                set_motor_pin_modes(PWM_GPIO_CONFIG, DIRECTION_GPIO_CONFIG);
                write(TIM2 + CR1, (1 << 7) | 1);
            }
            ok
        };
        (
            Self {
                _pwm: pwm,
                _deadline: deadline,
                direction: [0; 2],
                deadline_armed: false,
            },
            deadline_ok,
        )
    }

    /// Only for a single-wheel bench pulse or its first zero step. Read
    /// the pad inputs, not just the GPIO output latch. Leave IRQs enabled
    /// throughout and never touch the hardware cutoff from this check.
    pub fn check_jog_pins(&self, requested: [i16; 2]) -> bool {
        (requested[0] == 0 || requested[1] == 0) && self.check_output_pins(requested)
    }

    /// Verify both PWM pads for a bounded one-wheel observation.
    fn check_output_pins(&self, requested: [i16; 2]) -> bool {
        // The hardware writer clamps out-of-range values. The diagnostic
        // still rejects such a request rather than validating its clamp.
        if requested
            .iter()
            .any(|value| value.unsigned_abs() > PWM_PERIOD)
        {
            return false;
        }
        let output = MotorOutput::from_request(requested);
        let (selected, require_high) = output.pwm_readback_masks();
        let expected = output.direction_high;
        // SAFETY: read-only checks on already reserved peripheral registers.
        unsafe {
            if tripped()
                || read(TIM2 + CR1) & 0xffff != 0x81
                || read(TIM2 + CCER) & 0xffff != PWM_ENABLE
                || read(TIM2 + PSC) != 0
                || read(TIM2 + ARR) != PWM_ARR
                || read(TIM2 + CCMR2) & 0xffff != 0x6868
                || read(TIM2 + CCR4) != u32::from(output.ccr4)
                || read(TIM2 + CCR3) != u32::from(output.ccr3)
                || read(AFIO_MAPR) & (3 << 8) != 0
                || read(GPIOA) & 0xff00 != PWM_GPIO_CONFIG
                || read(GPIOB + 4) & 0xffff_0000 != DIRECTION_GPIO_CONFIG
                || read(GPIOB + 8) & DIRECTION_MASK != expected
            {
                return false;
            }
            // Wait one PWM period (1000 CPU cycles at 72 kHz) for the new
            // compare preload to take effect, then observe three periods.
            let start = DWT::cycle_count();
            let initial_count = read(TIM2 + CNT);
            let mut timer_running = false;
            let mut high = 0;
            let mut low = 0;
            for _ in 0..1024 {
                let elapsed = DWT::cycle_count().wrapping_sub(start);
                if elapsed < 1000 {
                    continue;
                }
                if !timer_running {
                    timer_running = read(TIM2 + CNT) != initial_count;
                }
                let pads = read(GPIOA + 8) & PWM_MASK;
                if pads & !selected != 0 {
                    return false;
                }
                high |= pads;
                low |= !pads & PWM_MASK;
                if elapsed >= 4000 {
                    return !tripped()
                        && read(GPIOB + 8) & DIRECTION_MASK == expected
                        && timer_running
                        && low == PWM_MASK
                        && high & require_high == require_high;
                }
            }
        }
        false
    }

    /// Nonzero outputs change only after verifying the independent
    /// deadline has not expired. The same critical section covers the
    /// pending UIF check, PWM writes and re-arming the one-shot.
    pub fn apply(&mut self, values: [i16; 2]) -> bool {
        // Clamp at the hardware period. Values are [M1, M2] mapped to [CH4, CH3].
        self.apply_output(MotorOutput::from_request(values))
    }

    /// Closed-loop balancing uses the vendor's positive direction pins
    /// at zero PWM. Safety stops and bench pulses must continue to use apply.
    pub fn apply_balance(&mut self, values: [i16; 2]) -> bool {
        self.apply_output(MotorOutput::for_balance(values))
    }

    fn apply_output(&mut self, output: MotorOutput) -> bool {
        let signs = output.signs;
        cortex_m::interrupt::free(|_| unsafe {
            // The last duty transaction records whether a deadline exists.
            // Direction can be positive at zero PWM, and CEN automatically
            // clears on expiry, so neither is an armed test.
            let armed = self.deadline_armed;
            if tripped()
                || (armed
                    && (read(TIM1 + DIER) & UIE == 0
                        || read(TIM1 + SR) & UIF != 0
                        || read(TIM1 + CR1) & 1 == 0))
            {
                emergency_stop();
                return false;
            }
            if !output.has_duty() {
                // Transfer zero compares immediately before setting
                // directions. The cutoff remains off even if the closed
                // loop keeps both bridges in the factory brake state.
                write(TIM2 + CCR4, 0);
                write(TIM2 + CCR3, 0);
                write(TIM2 + EGR, 1);
                write(GPIOB + 0x10, output.direction_bsrr());
                write(TIM1 + CR1, DEADLINE_MODE);
                if armed && read(TIM1 + SR) & UIF != 0 {
                    emergency_stop();
                    return false;
                }
                write(TIM1 + DIER, 0);
                write(TIM1 + SR, 0);
                pac::NVIC::unpend(pac::Interrupt::TIM1_UP);
                self.direction = signs;
                self.deadline_armed = false;
                return true;
            }

            let changed = output.changed_from(self.direction);
            if changed[0] || changed[1] {
                // Ensure any changing bridge has no active PWM duty before
                // touching its input pins. New compares become active only
                // at a subsequent PWM update.
                if changed[0] {
                    write(TIM2 + CCR4, 0);
                }
                if changed[1] {
                    write(TIM2 + CCR3, 0);
                }
                write(TIM2 + EGR, 1);
                write(GPIOB + 0x10, output.direction_bsrr());
                self.direction = signs;
            }

            // Refresh the independent cutoff before committing nonzero duty.
            // Do not clear an already-expired UIF: if the old deadline
            // crosses while interrupts are masked, latch the fault instead.
            write(TIM1 + CR1, DEADLINE_MODE);
            if !armed {
                write(TIM1 + DIER, 0);
                write(TIM1 + SR, 0);
                pac::NVIC::unpend(pac::Interrupt::TIM1_UP);
            }
            if read(TIM1 + SR) & UIF != 0 {
                emergency_stop();
                return false;
            }
            write(TIM1 + CNT, 0);
            write(TIM1 + DIER, UIE);
            write(TIM1 + CR1, DEADLINE_MODE | 1);
            write(TIM2 + CCR4, u32::from(output.ccr4));
            write(TIM2 + CCR3, u32::from(output.ccr3));
            self.deadline_armed = true;
            true
        })
    }
}

pub struct Encoders {
    _tim3: pac::TIM3,
    _tim4: pac::TIM4,
}

impl Encoders {
    pub fn init(first: pac::TIM3, second: pac::TIM4) -> Self {
        // SAFETY: exclusive timer ownership, pins PA6/7 and PB6/7
        // configured as floating inputs, matching the original board.
        unsafe {
            write(GPIOA, (read(GPIOA) & 0x00ff_ffff) | 0x4400_0000);
            write(GPIOB, (read(GPIOB) & 0x00ff_ffff) | 0x4400_0000);
            write(RCC_APB1RSTR, read(RCC_APB1RSTR) | 6);
            write(RCC_APB1RSTR, read(RCC_APB1RSTR) & !6);
            for timer in [TIM3, TIM4] {
                write(timer + PSC, 0);
                write(timer + ARR, 0xffff);
                write(timer + CCMR1, output_map::ENCODER_CCMR1);
                write(timer + CCER, output_map::ENCODER_CCER);
                write(timer + SMCR, 3); // encoder mode 3 (TI1 + TI2)
                write(timer + EGR, 1);
                write(timer + CNT, 0);
                write(timer + SR, 0);
                write(timer + CR1, 1);
            }
        }
        Self {
            _tim3: first,
            _tim4: second,
        }
    }

    /// Physical wiring order: M1 (TIM3), M2 (TIM4). App owns the sign
    /// convention and wrapping difference; never reset live counters.
    pub fn counts(&self) -> [u16; 2] {
        unsafe { [read(TIM3 + CNT) as u16, read(TIM4 + CNT) as u16] }
    }
}
