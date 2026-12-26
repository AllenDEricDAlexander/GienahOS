//! Four-wire resistive touch controller. Short, interruptible mode-0 transfers
//! on dedicated GPIOs. Leave PD1:PD0 clear so PENIRQ works between conversions.
use gienah_hal::{InputPin, OutputPin};

pub struct Xpt2046<O, I, D> {
    cs: O,
    clock: O,
    mosi: O,
    miso: I,
    pen: I,
    delay_us: D,
}

impl<O: OutputPin, I: InputPin, D: FnMut(u32)> Xpt2046<O, I, D> {
    pub fn new(mut cs: O, mut clock: O, mut mosi: O, miso: I, pen: I, delay_us: D) -> Self {
        cs.set_high();
        clock.set_low();
        mosi.set_low();
        Self {
            cs,
            clock,
            mosi,
            miso,
            pen,
            delay_us,
        }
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

    /// Return one stable pair in ADC units. Reject open circuits, fast motion,
    /// and release during conversion. No SPI traffic while the pen is up.
    pub fn read(&mut self) -> Option<(u16, u16)> {
        if !self.pressed() {
            return None;
        }
        let mut axis = |cmd| {
            let mut readings = [self.convert(cmd), self.convert(cmd), self.convert(cmd)];
            readings.sort_unstable();
            let [min, mid, max] = readings;
            ((16..4080).contains(&mid) && (mid - min).min(max - mid) < 90).then_some(mid)
        };
        let x = axis(0xd0)?;
        let y = axis(0x90)?;
        self.pressed().then_some((x, y))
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
            Input::Data(samples, Cell::new(0)),
            Input::Pen(&up),
            |_| {
                if edges.get() >= release_at {
                    up.set(true)
                }
            },
        );
        let data = tp.read();
        assert!(cs.get() && !clk.get() && !tx.get());
        (data, edges.get())
    }
    #[test]
    fn median_ignores_outlier_and_discards_spi_padding() {
        assert_eq!(
            run(&[1011, 3010, 1015, 2090, 2093, 2], u32::MAX),
            (Some((1015, 2090)), 144)
        );
    }
    #[test]
    fn absent_disconnected_and_released_contacts_are_not_clicks() {
        assert_eq!(run(&[], 0), (None, 0));
        for edge in [1, 72, 133, 144] {
            assert_eq!(run(&[501, 502, 503, 1876, 1879, 1881], edge).0, None);
        }
        for values in [[0; 3], [4095; 3], [600, 1655, 2214]] {
            assert_eq!(run(&values, u32::MAX), (None, 72));
        }
    }
}
