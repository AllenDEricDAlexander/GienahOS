//! Non-Blocking 6-Mode Onboard LED Effect Engine (`led_controller.h` -> GienahOS RTOS Task).
//!
//! Supports `OFF`, `ON`, `SLOW_BLINK`, `FAST_BLINK`, `BREATHE` (active-low PWM triangle wave),
//! and `SOS` (18-step Morse SOS pattern) with deterministic RTOS tick timing.

use crate::device;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedMode {
    Off,
    On,
    SlowBlink,
    FastBlink,
    Breathe,
    Sos,
}

impl LedMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::On => "ON",
            Self::SlowBlink => "SLOW_BLINK",
            Self::FastBlink => "FAST_BLINK",
            Self::Breathe => "BREATHE",
            Self::Sos => "SOS",
        }
    }
}

/// Morse SOS step durations in ms: 3 short (`150`), 3 long (`450`), 3 short (`150`), word pause (`1000`).
const SOS_DURATIONS_MS: [u32; 18] = [
    150, 150, 150, 150, 150, 300, 450, 150, 450, 150, 450, 300, 150, 150, 150, 150, 150, 1000,
];

pub struct LedEffectController<const PIN: u8> {
    mode: LedMode,
    blink_interval_ms: u32,
    last_step_ms: u32,
    physical_on: bool,
    breathe_val: i16,
    breathe_step: i16,
    sos_index: usize,
    sos_on: bool,
}

impl<const PIN: u8> LedEffectController<PIN> {
    pub const fn new() -> Self {
        Self {
            mode: LedMode::Off,
            blink_interval_ms: 1_000,
            last_step_ms: 0,
            physical_on: false,
            breathe_val: 0,
            breathe_step: 5,
            sos_index: 0,
            sos_on: false,
        }
    }

    pub const fn mode(&self) -> LedMode {
        self.mode
    }

    pub const fn state_name(&self) -> &'static str {
        self.mode.as_str()
    }

    pub fn set_by_action(&mut self, action: &str, interval_ms: u32, now_ms: u32) -> bool {
        let act = action.trim();
        if act.eq_ignore_ascii_case("ON") {
            self.set_mode(LedMode::On, interval_ms, now_ms);
            true
        } else if act.eq_ignore_ascii_case("OFF") {
            self.set_mode(LedMode::Off, interval_ms, now_ms);
            true
        } else if act.eq_ignore_ascii_case("SLOW_BLINK") || act.eq_ignore_ascii_case("BLINK") {
            let iv = if interval_ms >= 100 {
                interval_ms
            } else {
                1_000
            };
            self.set_mode(LedMode::SlowBlink, iv, now_ms);
            true
        } else if act.eq_ignore_ascii_case("FAST_BLINK") {
            self.set_mode(LedMode::FastBlink, 200, now_ms);
            true
        } else if act.eq_ignore_ascii_case("BREATHE") {
            self.set_mode(LedMode::Breathe, 25, now_ms);
            true
        } else if act.eq_ignore_ascii_case("SOS") {
            self.set_mode(LedMode::Sos, 150, now_ms);
            true
        } else {
            false
        }
    }

    pub fn set_mode(&mut self, mode: LedMode, interval_ms: u32, now_ms: u32) {
        self.mode = mode;
        if (100..=10_000).contains(&interval_ms) {
            self.blink_interval_ms = interval_ms;
        }
        self.last_step_ms = now_ms;
        self.breathe_val = 0;
        self.breathe_step = 5;
        self.sos_index = 0;

        match mode {
            LedMode::On => {
                self.physical_on = true;
                Self::drive_digital(true);
            }
            LedMode::Off => {
                self.physical_on = false;
                Self::drive_digital(false);
            }
            LedMode::Breathe => {
                Self::drive_pwm(0);
            }
            LedMode::Sos => {
                self.sos_on = true;
                Self::drive_digital(true);
            }
            LedMode::SlowBlink | LedMode::FastBlink => {
                self.physical_on = true;
                Self::drive_digital(true);
            }
        }
    }

    pub fn step(&mut self, now_ms: u32) {
        let elapsed = now_ms.wrapping_sub(self.last_step_ms);
        match self.mode {
            LedMode::Off | LedMode::On => {}
            LedMode::SlowBlink | LedMode::FastBlink => {
                let iv = if self.mode == LedMode::FastBlink {
                    200
                } else {
                    self.blink_interval_ms
                };
                if elapsed >= iv {
                    self.last_step_ms = now_ms;
                    self.physical_on = !self.physical_on;
                    Self::drive_digital(self.physical_on);
                }
            }
            LedMode::Breathe => {
                if elapsed >= 25 {
                    self.last_step_ms = now_ms;
                    self.breathe_val += self.breathe_step;
                    if self.breathe_val >= 255 {
                        self.breathe_val = 255;
                        self.breathe_step = -5;
                    } else if self.breathe_val <= 0 {
                        self.breathe_val = 0;
                        self.breathe_step = 5;
                    }
                    Self::drive_pwm(self.breathe_val as u8);
                }
            }
            LedMode::Sos => {
                if elapsed >= SOS_DURATIONS_MS[self.sos_index] {
                    self.last_step_ms = now_ms;
                    self.sos_index = (self.sos_index + 1) % SOS_DURATIONS_MS.len();
                    self.sos_on = (self.sos_index % 2) == 0;
                    Self::drive_digital(self.sos_on);
                }
            }
        }
    }

    fn drive_digital(logical_on: bool) {
        let _ = device::with_pwm_owned(crate::resource::Owner::LED, |p| p.disable_pwm(PIN));
        // NodeMCU GPIO2 LED is active-low (`LOW` = lit, `HIGH` = off)
        let _ = device::with_gpio_owned(crate::resource::Owner::LED, |g| {
            g.write_pin(PIN, !logical_on)
        });
    }

    fn drive_pwm(brightness_0_255: u8) {
        // Active-low PWM permille (`1000` = dark, `0` = full brightness)
        let duty_on = ((brightness_0_255 as u32) * 1_000) / 255;
        let active_low_duty = (1_000u32.saturating_sub(duty_on)) as u16;
        if device::with_pwm_owned(crate::resource::Owner::LED, |p| {
            p.set_pwm(PIN, 1_000, active_low_duty)
        })
        .is_err()
        {
            let _ = device::with_gpio_owned(crate::resource::Owner::LED, |g| {
                g.write_pin(PIN, brightness_0_255 < 128)
            });
        }
    }
}

impl<const PIN: u8> Default for LedEffectController<PIN> {
    fn default() -> Self {
        Self::new()
    }
}
