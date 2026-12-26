//! Z400 panel wiring. CN5 DAT and J10 are jumpers from the expansion headers.
use super::{pac, Pin};
use gienah_hal::{HalError, OpenDrainPin};
use gienah_os::drivers::xpt2046::Xpt2046;
use gienah_panel::{
    peripherals::{LightOutputs, TouchSample, TouchScreen},
    rtc::{ClockBackend, Source},
};
use gienah_stm32f1_hal::{
    rtc::{self, Stm32Rtc},
    ws2812::{Stm32Ws2812, BUFFER_LEN},
    GpioPort::{B, C, F},
    Stm32Clock, Stm32OpenDrainPin,
};

pub struct Rtc(pub Stm32Rtc);
impl ClockBackend for Rtc {
    fn poll(&mut self, now_ms: u32) -> Source {
        match self.0.poll(now_ms) {
            rtc::Source::Starting => Source::Starting,
            rtc::Source::Lse => Source::Lse,
            rtc::Source::Lsi => Source::Lsi,
            rtc::Source::HseDiv128 => Source::HseDiv128,
            rtc::Source::Unavailable => Source::Unavailable,
        }
    }
    fn read_seconds(&mut self) -> Result<Option<u32>, HalError> {
        self.0.read_seconds()
    }
    fn set_seconds(&mut self, seconds: u32) -> Result<(), HalError> {
        self.0.set_seconds(seconds)
    }
}

type Digitizer = Xpt2046<Pin, Pin, fn(u32)>;
pub struct Touch(Option<Digitizer>);
impl Touch {
    pub fn new(clock: Stm32Clock) -> Self {
        // A reduced STM32 target can omit port F altogether. Never touch
        // its BSRR unless the APB2 gate was enabled and read back.
        if F.require_clock().is_err() {
            return Self(None);
        }
        let delay: fn(u32) = if clock.sysclk_hz == 72_000_000 {
            |us| cortex_m::asm::delay(us * 72)
        } else {
            |us| cortex_m::asm::delay(us * 8)
        };
        // PB2 also straps BOOT1. It is always an input.
        Self(Some(Xpt2046::new(
            Pin::into_push_pull_output(F, 11, true),
            Pin::into_push_pull_output(B, 1, false),
            Pin::into_push_pull_output(F, 9, false),
            Pin::into_input(B, 2, true),
            Pin::into_input(F, 10, true),
            delay,
        )))
    }
}
impl TouchScreen for Touch {
    // Measured at the four 30-pixel inset targets on the 3.5" landscape TFT.
    const DEFAULT_POINTS: [(u16, u16); 4] = [(733, 3592), (885, 586), (3581, 660), (3488, 3615)];
    fn sample(&mut self) -> TouchSample {
        let Some(sensor) = self.0.as_mut() else {
            return TouchSample::Up;
        };
        if !sensor.pressed() {
            return TouchSample::Up;
        }
        match sensor.read() {
            Some((x, y)) => TouchSample::Down(x, y),
            None => TouchSample::Noise,
        }
    }
}

pub struct Lights {
    matrix: Result<Stm32Ws2812, HalError>,
    bar: [Stm32OpenDrainPin; 8],
}
impl Lights {
    pub fn new(timer: pac::TIM1, dma: pac::DMA1, clock: Stm32Clock) -> Self {
        let buffer = cortex_m::singleton!(:[u16; BUFFER_LEN]=[0; BUFFER_LEN]).unwrap();
        Self {
            matrix: Stm32Ws2812::new(timer, dma, clock, buffer),
            bar: core::array::from_fn(|i| Stm32OpenDrainPin::new(C, i as u8)),
        }
    }
}

impl LightOutputs for Lights {
    fn write(&mut self, pixels: &[[u8; 3]; 25], bar: u8) -> Result<(), HalError> {
        // J10 LEDs are active low. Release unused pins instead of sourcing
        // current from the MCU into the resistor arrays.
        for (i, pin) in self.bar.iter_mut().enumerate() {
            if bar & (1 << i) != 0 {
                pin.drive_low();
            } else {
                pin.release_high();
            }
        }
        self.matrix.as_mut().map_err(|err| *err)?.show(pixels)
    }
}
