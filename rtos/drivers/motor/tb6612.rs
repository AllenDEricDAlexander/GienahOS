//! Chip-agnostic TB6612FNG dual H-bridge PWM compare, atomic GPIO `BSRR`
//! direction control, short-brake zero handling, and direction-change blanking.
//!
//! Each TB6612FNG bridge channel takes two CMOS direction pins (`IN1`, `IN2`)
//! and one PWM duty pin:
//! - `IN1 = H, IN2 = L, PWM = H/PWM` → forward drive
//! - `IN1 = L, IN2 = H, PWM = H/PWM` → reverse drive
//! - `IN1 = H, IN2 = L, PWM = L`     → short brake without direction pin chatter
//! - `IN1 = L, IN2 = L, PWM = L`     → stop / high-impedance coast
//!
//! Pure `const`-evaluatable value mapping keeps peripheral register order and
//! critical-section timing under board-level safety control while sharing the
//! signed saturation, atomic `BSRR` synthesis, sign-flip blanking detection,
//! and PWM readback mask rules across boards.

/// GPIO pin masks for one TB6612FNG H-bridge channel on a 16-bit GPIO port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tb6612ChannelConfig {
    /// Single-bit 16-bit GPIO mask asserted for positive command (`+1`).
    pub positive_pin: u32,
    /// Single-bit 16-bit GPIO mask asserted for negative command (`-1`).
    pub negative_pin: u32,
    /// Timer PWM output GPIO pad mask used for hardware pad readback verification.
    pub pwm_pad: u32,
}

impl Tb6612ChannelConfig {
    pub const fn new(positive_pin: u32, negative_pin: u32, pwm_pad: u32) -> Self {
        Self {
            positive_pin,
            negative_pin,
            pwm_pad,
        }
    }

    #[inline]
    pub const fn direction_mask(self) -> u32 {
        self.positive_pin | self.negative_pin
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.positive_pin != 0
            && self.negative_pin != 0
            && self.pwm_pad != 0
            && (self.positive_pin & !0xffff) == 0
            && (self.negative_pin & !0xffff) == 0
            && (self.pwm_pad & !0xffff) == 0
            && self.positive_pin.is_power_of_two()
            && self.negative_pin.is_power_of_two()
            && self.pwm_pad.is_power_of_two()
            && (self.positive_pin & self.negative_pin) == 0
    }
}

/// Reusable dual H-bridge configuration for a TB6612FNG driver IC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tb6612BridgeMap {
    /// Channel 0 and Channel 1 pin definitions on the shared direction/PWM ports.
    pub channels: [Tb6612ChannelConfig; 2],
    /// Full-scale PWM compare value (`ARR + 1` in up-counting PWM mode 1).
    pub pwm_period: u16,
    /// Minimum compare threshold whose high pulse is wide enough to require
    /// observing both high and low levels in a bounded software GPIO poll.
    pub readback_high_threshold: u16,
}

impl Tb6612BridgeMap {
    /// Construct a dual H-bridge mapper. Call [`Self::is_valid`] in a `const`
    /// assertion to verify pin disjointness at compile time.
    pub const fn new(
        channels: [Tb6612ChannelConfig; 2],
        pwm_period: u16,
        readback_high_threshold: u16,
    ) -> Self {
        Self {
            channels,
            pwm_period,
            readback_high_threshold,
        }
    }

    /// Verify that `pwm_period > 0` and all four direction pins and two PWM
    /// pads are distinct 16-bit single-pin masks.
    pub const fn is_valid(&self) -> bool {
        let a = self.channels[0];
        let b = self.channels[1];
        self.pwm_period > 0
            && a.is_valid()
            && b.is_valid()
            && (a.direction_mask() & b.direction_mask()) == 0
            && (a.pwm_pad & b.pwm_pad) == 0
    }

    /// Combined 16-bit GPIO mask of all four owned direction pins.
    #[inline]
    pub const fn direction_mask(&self) -> u32 {
        self.channels[0].direction_mask() | self.channels[1].direction_mask()
    }

    /// Combined GPIO mask of both timer PWM output pads.
    #[inline]
    pub const fn pwm_mask(&self) -> u32 {
        self.channels[0].pwm_pad | self.channels[1].pwm_pad
    }

    /// Atomic 32-bit GPIO `BSRR` word driving all four direction pins low.
    #[inline]
    pub const fn safe_stop_bsrr(&self) -> u32 {
        (self.direction_mask() & 0xffff) << 16
    }

    /// Map signed commands `[ch0, ch1]` with coast/stop (`IN1=0, IN2=0`) at zero duty.
    #[inline]
    pub const fn map_request(&self, values: [i16; 2]) -> Tb6612DualOutput {
        self.map_with_zero_sign(values, 0)
    }

    /// Map signed commands `[ch0, ch1]` for closed-loop control, keeping the
    /// positive direction asserted at zero compare (`CCR=0` holds PWM low for
    /// TB6612 short-brake mode without toggling direction pins across zero).
    #[inline]
    pub const fn map_closed_loop(&self, values: [i16; 2]) -> Tb6612DualOutput {
        self.map_with_zero_sign(values, 1)
    }

    /// Map signed commands `[ch0, ch1]` using `zero_sign` (`-1`, `0`, or `+1`)
    /// whenever a channel's requested duty is `0`.
    pub const fn map_with_zero_sign(&self, values: [i16; 2], zero_sign: i8) -> Tb6612DualOutput {
        let normalized_zero = if zero_sign > 0 {
            1
        } else if zero_sign < 0 {
            -1
        } else {
            0
        };

        let mut signs = [0i8; 2];
        let mut duties = [0u16; 2];
        let mut direction_high = 0u32;
        let mut selected_pads = 0u32;
        let mut require_high_pads = 0u32;

        let mut idx = 0;
        while idx < 2 {
            let value = values[idx];
            let sign = if value == 0 {
                normalized_zero
            } else if value > 0 {
                1
            } else {
                -1
            };
            signs[idx] = sign;

            let abs_val = value.unsigned_abs();
            let duty = if abs_val > self.pwm_period {
                self.pwm_period
            } else {
                abs_val
            };
            duties[idx] = duty;

            let ch = self.channels[idx];
            if sign > 0 {
                direction_high |= ch.positive_pin;
            } else if sign < 0 {
                direction_high |= ch.negative_pin;
            }

            if duty > 0 {
                selected_pads |= ch.pwm_pad;
                if duty >= self.readback_high_threshold {
                    require_high_pads |= ch.pwm_pad;
                }
            }
            idx += 1;
        }

        Tb6612DualOutput {
            signs,
            duties,
            direction_high,
            direction_mask: self.direction_mask(),
            pwm_pads: (selected_pads, require_high_pads),
        }
    }
}

/// Pure electrical output state for two TB6612FNG channels on one control step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tb6612DualOutput {
    /// Active direction polarity (`-1`, `0`, or `+1`) for `[ch0, ch1]`.
    pub signs: [i8; 2],
    /// Saturated unsigned PWM compare counts (`0..=pwm_period`) for `[ch0, ch1]`.
    pub duties: [u16; 2],
    /// Target GPIO output level bits across the four direction pins.
    pub direction_high: u32,
    /// Complete 16-bit mask of the four owned direction pins.
    pub direction_mask: u32,
    /// `(selected_pads, require_high_pads)` bitmasks for PWM output verification.
    pub pwm_pads: (u32, u32),
}

impl Tb6612DualOutput {
    /// Returns `true` when either H-bridge channel requests nonzero PWM duty.
    #[inline]
    pub const fn has_duty(self) -> bool {
        self.duties[0] != 0 || self.duties[1] != 0
    }

    /// Atomic 32-bit STM32-style GPIO `BSRR` value setting active direction
    /// pins in bits `0..16` and resetting inactive owned pins in bits `16..32`.
    #[inline]
    pub const fn direction_bsrr(self) -> u32 {
        let set = self.direction_high & 0xffff;
        let reset = (self.direction_mask & !self.direction_high) & 0xffff;
        set | (reset << 16)
    }

    /// Identify channels whose direction polarity changed relative to `previous`
    /// so the caller can blank active PWM compares before flipping `IN1`/`IN2`.
    #[inline]
    pub const fn changed_from(self, previous: [i8; 2]) -> [bool; 2] {
        [self.signs[0] != previous[0], self.signs[1] != previous[1]]
    }

    /// Return `(selected_pads, require_high_pads)` for GPIO IDR pulse verification.
    #[inline]
    pub const fn pwm_readback_masks(self) -> (u32, u32) {
        self.pwm_pads
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_MAP: Tb6612BridgeMap = Tb6612BridgeMap::new(
        [
            Tb6612ChannelConfig::new(1 << 12, 1 << 13, 1 << 3),
            Tb6612ChannelConfig::new(1 << 15, 1 << 14, 1 << 2),
        ],
        1000,
        40,
    );
    const _: () = assert!(TEST_MAP.is_valid());

    #[test]
    fn config_validation_rejects_overlapping_or_out_of_range_masks() {
        assert!(TEST_MAP.is_valid());
        assert_eq!(TEST_MAP.direction_mask(), 0xf000);
        assert_eq!(TEST_MAP.pwm_mask(), 0x000c);
        assert_eq!(TEST_MAP.safe_stop_bsrr(), 0xf000_0000);

        let zero_period = Tb6612BridgeMap::new(TEST_MAP.channels, 0, 40);
        assert!(!zero_period.is_valid());

        let shared_dir = Tb6612BridgeMap::new(
            [
                Tb6612ChannelConfig::new(1 << 12, 1 << 13, 1 << 3),
                Tb6612ChannelConfig::new(1 << 13, 1 << 14, 1 << 2),
            ],
            1000,
            40,
        );
        assert!(!shared_dir.is_valid());

        let same_pin = Tb6612ChannelConfig::new(1 << 5, 1 << 5, 1 << 2);
        assert!(!same_pin.is_valid());

        let multi_bit = Tb6612ChannelConfig::new(0x3, 1 << 4, 1 << 2);
        assert!(!multi_bit.is_valid());

        let above_16bit = Tb6612ChannelConfig::new(1 << 16, 1 << 4, 1 << 2);
        assert!(!above_16bit.is_valid());
    }

    #[test]
    fn signed_commands_saturate_and_synthesize_atomic_bsrr_words() {
        let extreme = TEST_MAP.map_request([i16::MIN, i16::MAX]);
        assert_eq!(extreme.signs, [-1, 1]);
        assert_eq!(extreme.duties, [1000, 1000]);
        assert!(extreme.has_duty());
        assert_eq!(extreme.direction_high, (1 << 13) | (1 << 15));
        assert_eq!(extreme.direction_bsrr(), 0x5000_a000);

        let fwd = TEST_MAP.map_request([240, 180]);
        assert_eq!(fwd.signs, [1, 1]);
        assert_eq!(fwd.duties, [240, 180]);
        assert_eq!(fwd.direction_bsrr(), 0x6000_9000);

        let rev = TEST_MAP.map_request([-240, -180]);
        assert_eq!(rev.signs, [-1, -1]);
        assert_eq!(rev.duties, [240, 180]);
        assert_eq!(rev.direction_bsrr(), 0x9000_6000);
        assert_eq!(rev.changed_from(fwd.signs), [true, true]);

        for c0 in [-500, -1, 0, 1, 500] {
            for c1 in [-500, -1, 0, 1, 500] {
                let out = TEST_MAP.map_request([c0, c1]);
                let set = out.direction_bsrr() & 0xffff;
                let reset = out.direction_bsrr() >> 16;
                assert_eq!(set & reset, 0);
                assert_eq!(set | reset, TEST_MAP.direction_mask());
                assert_eq!((set & 0x3000).count_ones(), u32::from(c0 != 0));
                assert_eq!((set & 0xc000).count_ones(), u32::from(c1 != 0));
            }
        }
    }

    #[test]
    fn closed_loop_short_brake_and_readback_thresholds_match_bridge_rules() {
        let coast = TEST_MAP.map_request([0, 0]);
        assert_eq!(coast.signs, [0, 0]);
        assert!(!coast.has_duty());
        assert_eq!(coast.direction_bsrr(), 0xf000_0000);
        assert_eq!(coast.pwm_readback_masks(), (0, 0));

        let brake = TEST_MAP.map_closed_loop([0, 0]);
        assert_eq!(brake.signs, [1, 1]);
        assert_eq!(brake.duties, [0, 0]);
        assert!(!brake.has_duty());
        assert_eq!(brake.direction_high, (1 << 12) | (1 << 15));
        assert_eq!(brake.direction_bsrr(), 0x6000_9000);
        assert_eq!(brake.pwm_readback_masks(), (0, 0));

        // Positive closed-loop step from short-brake zero requires no direction blanking.
        let pos = TEST_MAP.map_closed_loop([120, 0]);
        assert_eq!(pos.changed_from(brake.signs), [false, false]);

        // Negative step flips only channel 0.
        let neg = TEST_MAP.map_closed_loop([-120, 0]);
        assert_eq!(neg.changed_from(pos.signs), [true, false]);

        // Sub-threshold duty selects pad without requiring high observation in bounded poll.
        let short = TEST_MAP.map_request([39, -40]);
        assert_eq!(short.pwm_readback_masks(), (0x000c, 1 << 2));
    }
}
