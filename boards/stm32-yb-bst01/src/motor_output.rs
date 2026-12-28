//! Pure YB-BST01 motor wiring map. Inputs are signed electrical commands
//! in permille, after the app has applied the configured motor signs.
//! With the user's corrected harness, M1 is the physical right wheel
//! (vendor RightMotorOut), M2 is left (vendor LeftMotorOut).

// 0327 calls TIM_EncoderInterfaceConfig(BothEdge, BothEdge) followed
// by TIM_ICInit with the channel 1 defaults and ICFilter=6. Thus CC1P
// is cleared again, CC2P stays set. Do not write reserved CCxNP bits.
pub const ENCODER_CCER: u32 = (1 << 5) | 1;
pub const ENCODER_CCMR1: u32 = 0x0161;

pub const PWM_ARR: u32 = 999;
pub const PWM_PERIOD: u16 = (PWM_ARR + 1) as u16;
pub const M1_CCR: usize = 0x40; // TIM2 CH4, TB6612 bridge B, PA3
pub const M2_CCR: usize = 0x3c; // TIM2 CH3, TB6612 bridge A, PA2
pub const M1_PWM_PAD: u32 = 1 << 3;
pub const M2_PWM_PAD: u32 = 1 << 2;
pub const PWM_MASK: u32 = M1_PWM_PAD | M2_PWM_PAD;
pub const PWM_ENABLE: u32 = (1 << 12) | (1 << 8);
// STM32F103 GPIO configuration nibbles used by the original 0327 image:
// PA2/3 alternate-function push-pull 50 MHz, PB12..15 push-pull 50 MHz.
pub const PWM_GPIO_CONFIG: u32 = 0x0000_bb00;
pub const DIRECTION_GPIO_CONFIG: u32 = 0x3333_0000;

const M1_POSITIVE: u32 = 1 << 12;
const M1_NEGATIVE: u32 = 1 << 13;
const M2_POSITIVE: u32 = 1 << 15;
const M2_NEGATIVE: u32 = 1 << 14;
pub const DIRECTION_MASK: u32 = M1_POSITIVE | M1_NEGATIVE | M2_POSITIVE | M2_NEGATIVE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotorOutput {
    // Every two-element array is ordered M1, M2 unless explicitly named CCR3/4.
    // Direction pin state, which is positive even at zero duty in balance.
    pub signs: [i8; 2],
    pub ccr4: u16,
    pub ccr3: u16,
    pub direction_high: u32,
}

impl MotorOutput {
    /// Convert the requested electrical duties to the two compare values
    /// and the complete GPIOB direction state. PWM1 with CCR=ARR+1 is 100%.
    pub fn from_request(values: [i16; 2]) -> Self {
        Self::with_zero_direction(values, 0)
    }

    /// The official closed loop sets the positive direction even when its
    /// requested voltage is zero. CCR=0 keeps PWM low (short brake).
    pub fn for_balance(values: [i16; 2]) -> Self {
        Self::with_zero_direction(values, 1)
    }

    fn with_zero_direction(values: [i16; 2], zero_direction: i8) -> Self {
        let signs = values.map(|value| {
            if value == 0 {
                zero_direction
            } else {
                value.signum() as i8
            }
        });
        let duties = values.map(|value| value.unsigned_abs().min(PWM_PERIOD));
        let m1_dir = match signs[0] {
            1 => M1_POSITIVE,
            -1 => M1_NEGATIVE,
            _ => 0,
        };
        let m2_dir = match signs[1] {
            1 => M2_POSITIVE,
            -1 => M2_NEGATIVE,
            _ => 0,
        };
        Self {
            signs,
            ccr4: duties[0],
            ccr3: duties[1],
            direction_high: m1_dir | m2_dir,
        }
    }

    /// A direction pin alone cannot energize either PWM channel.
    pub fn has_duty(self) -> bool {
        self.ccr4 != 0 || self.ccr3 != 0
    }

    /// Atomic set/reset of the four owned direction outputs on GPIOB.
    pub fn direction_bsrr(self) -> u32 {
        self.direction_high | ((DIRECTION_MASK & !self.direction_high) << 16)
    }

    /// Bridges whose sign is changing must first have their old PWM removed.
    pub fn changed_from(self, previous: [i8; 2]) -> [bool; 2] {
        [self.signs[0] != previous[0], self.signs[1] != previous[1]]
    }

    /// Pads with a nonzero compare, and those with sufficiently long
    /// high pulses to require observing both levels in a software poll.
    pub fn pwm_readback_masks(self) -> (u32, u32) {
        let mut selected = 0;
        let mut require_high = 0;
        for (duty, pad) in [(self.ccr4, M1_PWM_PAD), (self.ccr3, M2_PWM_PAD)] {
            if duty > 0 {
                selected |= pad;
                if duty >= 40 {
                    require_high |= pad;
                }
            }
        }
        (selected, require_high)
    }
}
