//! Four-wire resistive touch controller. Short, interruptible mode-0 transfers
//! on dedicated GPIOs. Leave PD1:PD0 clear so PENIRQ works between conversions.
use gienah_hal::{InputPin, OutputPin};

// Differential 12-bit conversions with PD1:PD0 = 00 (PENIRQ enabled).
const READ_X: u8 = 0xd0;
const READ_Y: u8 = 0x90;
const READ_Z1: u8 = 0xb0;
const READ_Z2: u8 = 0xc0;

/// One contact, in controller coordinates. Z1 and Z2 are ADC counts, not force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contact {
    pub x: u16,
    pub y: u16,
    pub z1: u16,
    pub z2: u16,
}

impl Contact {
    /// A valid corner can have high Z2. Reject saturation of both pressure
    /// channels together, even if X briefly falls inside the coordinate range.
    pub fn pressure_saturated(self) -> bool {
        self.z1 >= 3500 && self.z2 >= 3900
    }

    pub fn position(self) -> Option<(u16, u16)> {
        ((16..4080).contains(&self.x)
            && (16..4080).contains(&self.y)
            && self.z1 > 0
            && self.z2 > self.z1
            && !self.pressure_saturated())
        .then_some((self.x, self.y))
    }
}

pub struct Xpt2046<O, I, D> {
    cs: O,
    clock: O,
    mosi: O,
    miso: I,
    pen: I,
    delay_us: D,
}

impl<O: OutputPin, I: InputPin, D: FnMut(u32)> Xpt2046<O, I, D> {
    /// Initialize the bus and arm pen detection even after a full power loss.
    pub fn new(mut cs: O, mut clock: O, mut mosi: O, miso: I, pen: I, delay_us: D) -> Self {
        cs.set_high();
        clock.set_low();
        mosi.set_low();
        let mut controller = Self {
            cs,
            clock,
            mosi,
            miso,
            pen,
            delay_us,
        };
        // PENIRQ may stay inactive until a PD0=0 conversion completes. The
        // normal read path waits for PENIRQ, so prime both axes unconditionally
        // and discard these samples before accepting the first contact.
        controller.convert(READ_X);
        controller.convert(READ_Y);
        controller
    }

    pub fn pressed(&self) -> bool {
        self.pen.is_low()
    }

    /// SPI command followed by a null bit, 12 data bits and three padding bits.
    pub fn convert(&mut self, command: u8) -> u16 {
        self.cs.set_low();
        for bit in (0..8).rev() {
            self.mosi.set_level(command & (1 << bit) != 0);
            (self.delay_us)(1);
            self.clock.set_high();
            (self.delay_us)(1);
            self.clock.set_low();
        }
        self.mosi.set_low();
        (self.delay_us)(6);
        let mut value = 0;
        for _ in 0..16 {
            (self.delay_us)(1);
            self.clock.set_high();
            value = (value << 1) | u16::from(self.miso.is_high());
            (self.delay_us)(1);
            self.clock.set_low();
        }
        self.cs.set_high();
        (self.delay_us)(2);
        (value >> 3) & 0xfff
    }

    /// Preserve stable rail readings for fault diagnosis. A sample may still
    /// have an invalid position. Never report a release during a conversion.
    pub fn read_contact(&mut self) -> Option<Contact> {
        if !self.pressed() {
            return None;
        }
        let mut axis = |cmd| {
            let mut readings = [self.convert(cmd), self.convert(cmd), self.convert(cmd)];
            readings.sort_unstable();
            let [min, mid, max] = readings;
            ((mid - min).min(max - mid) < 90).then_some(mid)
        };
        let x = axis(READ_X)?;
        let y = axis(READ_Y)?;
        let z1 = self.convert(READ_Z1);
        let z2 = self.convert(READ_Z2);
        self.pressed().then_some(Contact { x, y, z1, z2 })
    }

    /// Return only usable two-axis positions. No SPI traffic while idle.
    pub fn read(&mut self) -> Option<(u16, u16)> {
        self.read_contact()?.position()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    struct Output<'a>(&'a Cell<bool>, &'a Cell<u32>);
    impl OutputPin for Output<'_> {
        fn set_high(&mut self) {
            if !self.0.replace(true) {
                self.1.set(self.1.get() + 1);
            }
        }
        fn set_low(&mut self) {
            self.0.set(false);
        }
    }
    enum Input<'a> {
        Pen(&'a Cell<bool>),
        Data(&'a [u16], Cell<usize>),
    }
    impl InputPin for Input<'_> {
        fn is_high(&self) -> bool {
            match self {
                Self::Pen(up) => up.get(),
                Self::Data(samples, bits) => {
                    let i = bits.get();
                    bits.set(i + 1);
                    let word = (samples[i / 16] << 3) | 0x8007;
                    word & (0x8000 >> (i % 16)) != 0
                }
            }
        }
    }
    #[test]
    fn cold_start_arms_penirq_before_waiting_for_a_press() {
        let (cs, clk, tx, up) = (
            Cell::new(false),
            Cell::new(false),
            Cell::new(false),
            Cell::new(true),
        );
        let (edges, selects, other) = (Cell::new(0), Cell::new(0), Cell::new(0));
        let wire = Cell::new(0u64);
        let mut tp = Xpt2046::new(
            Output(&cs, &selects),
            Output(&clk, &edges),
            Output(&tx, &other),
            Input::Data(&[0, 4095], Cell::new(0)),
            Input::Pen(&up),
            |_| {
                if clk.get() {
                    assert!(!cs.get());
                    wire.set((wire.get() << 1) | u64::from(tx.get()));
                }
            },
        );
        // CS initially goes high, then each full conversion ends with a rising edge.
        assert_eq!(selects.get(), 3);
        assert_eq!(edges.get(), 48);
        assert_eq!(wire.get(), 0xd0_00_00_90_00_00);
        assert!(cs.get() && !clk.get() && !tx.get());
        assert_eq!(tp.read(), None);
        assert_eq!(edges.get(), 48);
    }

    fn run(samples: &[u16], release_at: u32) -> (Option<(u16, u16)>, u32) {
        let (cs, clk, tx, up) = (
            Cell::new(false),
            Cell::new(false),
            Cell::new(false),
            Cell::new(release_at == 0),
        );
        let (edges, other) = (Cell::new(0), Cell::new(0));
        let mut tp = Xpt2046::new(
            Output(&cs, &other),
            Output(&clk, &edges),
            Output(&tx, &other),
            Input::Data(&[0, 4095], Cell::new(0)),
            Input::Pen(&up),
            |_| {
                if edges.get() >= release_at {
                    up.set(true)
                }
            },
        );
        // The press and its simulated release are relative to the first
        // coordinate read, independent of the power-up transactions.
        tp.miso = Input::Data(samples, Cell::new(0));
        edges.set(0);
        up.set(release_at == 0);
        let data = tp.read();
        assert!(cs.get() && !clk.get() && !tx.get());
        (data, edges.get())
    }
    #[test]
    fn median_ignores_outlier_and_discards_spi_padding() {
        assert_eq!(
            run(&[1011, 3010, 1015, 2090, 2093, 2, 550, 4050], u32::MAX),
            (Some((1015, 2090)), 192)
        );
    }
    #[test]
    fn absent_disconnected_and_released_contacts_are_not_clicks() {
        assert_eq!(run(&[], 0), (None, 0));
        for edge in [1, 72, 133, 144, 160, 192] {
            assert_eq!(
                run(&[501, 502, 503, 1876, 1879, 1881, 500, 3600], edge).0,
                None
            );
        }
        for values in [
            [0; 8],
            [4095; 8],
            [4095, 4094, 4091, 2154, 2156, 2147, 4087, 4091],
        ] {
            assert_eq!(run(&values, u32::MAX), (None, 192));
        }
        assert_eq!(run(&[600, 1655, 2214], u32::MAX), (None, 72));
    }

    #[test]
    fn saturated_pressure_cannot_turn_a_bad_axis_into_a_bottom_row_tap() {
        let bad = [3755, 3753, 3758, 3680, 3679, 3680, 3968, 4055];
        assert_eq!(run(&bad, u32::MAX).0, None);
        let corner = [3488, 3487, 3489, 3615, 3614, 3616, 576, 4050];
        assert_eq!(run(&corner, u32::MAX).0, Some((3488, 3615)));
    }
}
