//! 320 x 480 MIPI DCS panel on a 16-bit 8080 bus. The glass on JP5
//! reports zero manufacturer IDs. Verify its window and register behavior.
use gienah_hal::HalError;

const MADCTL: u8 = 0x36;
const COLMOD: u8 = 0x3a;

// The tested 3.5" module does not latch the MADCTL BGR bit. Swap the
// primaries once per run and leave the six green bits untouched.
fn panel_color(rgb: u16) -> u16 {
    ((rgb & 0x001f) << 11) | (rgb & 0x07e0) | (rgb >> 11)
}

trait Bus {
    fn command(&mut self, cmd: u8);
    fn data(&mut self, value: u16);
    fn read(&mut self) -> u8;
    fn delay_ms(&self, ms: u32);

    fn register(&mut self, cmd: u8) -> u8 {
        self.command(cmd);
        self.read(); // First read cycle is a dummy.
        self.read()
    }

    fn window_end(&mut self, cmd: u8) -> u16 {
        self.command(cmd);
        self.read();
        let start = u16::from_be_bytes([self.read(), self.read()]);
        let end = u16::from_be_bytes([self.read(), self.read()]);
        if start == 0 {
            end
        } else {
            0
        }
    }

    fn window(&mut self, cmd: u8, first: u16, last: u16) {
        self.command(cmd);
        for byte in [
            (first >> 8) as u8,
            first as u8,
            (last >> 8) as u8,
            last as u8,
        ] {
            self.data(byte.into());
        }
    }

    fn landscape_window(&mut self) {
        self.window(0x2a, 0, 479);
        self.window(0x2b, 0, 319);
    }
}

/// Synchronous (left, top, width, RGB565 pixels) write. Height is implicit.
pub type Blit<'a> = dyn FnMut(u16, u16, u16, &[u16]) + 'a;

fn update(bus: &mut impl Bus, draw: impl FnOnce(&mut Blit<'_>)) -> Result<(), HalError> {
    let mut valid = true;
    draw(&mut |x, y, w, pixels| {
        if !valid
            || w == 0
            || x >= 480
            || y >= 320
            || w > 480 - x
            || pixels.is_empty()
            || pixels.len() % w as usize != 0
            || pixels.len() / w as usize > (320 - y) as usize
        {
            valid = false;
            return;
        }
        let h = (pixels.len() / w as usize) as u16;
        bus.window(0x2a, x, x + w - 1);
        bus.window(0x2b, y, y + h - 1);
        bus.command(0x2c);
        for &rgb in pixels {
            bus.data(panel_color(rgb));
        }
    });
    // SWRESET preserves the last window on this panel. Always restore it,
    // including after malformed input, so the next probe sees the full size.
    bus.landscape_window();
    if valid {
        Ok(())
    } else {
        Err(HalError::InvalidChannel)
    }
}

fn show(
    bus: &mut impl Bus,
    landscape: u8,
    draw: impl FnOnce(&mut dyn FnMut(u16, u16)),
) -> Result<(), HalError> {
    // Hardware RESET is shared with NRST. A DCS reset leaves MADCTL and
    // the previous address window intact on the fitted 3.5" panel.
    bus.delay_ms(10);
    bus.command(0x01);
    bus.delay_ms(130);
    let window = (bus.window_end(0x2a), bus.window_end(0x2b));
    if !matches!(window, (319, 479) | (479, 319)) {
        return Err(HalError::NotAttached);
    }
    bus.command(0x11);
    bus.delay_ms(130);
    // Two independent readbacks reject stuck data pins and simple bus echoes.
    for (mode, format) in [(0x40, 0x66), (landscape, 0x55)] {
        bus.command(MADCTL);
        bus.data(mode.into());
        bus.command(COLMOD);
        bus.data(format);
        if bus.register(0x0b) & 0xe0 != mode & 0xe0 || bus.register(0x0c) != format as u8 {
            return Err(HalError::ProtocolError);
        }
    }
    bus.command(0x13);
    bus.landscape_window();
    if bus.window_end(0x2a) != 479 || bus.window_end(0x2b) != 319 {
        return Err(HalError::ProtocolError);
    }
    bus.command(0x2c);
    let mut left = 480 * 320usize;
    let mut valid = true;
    draw(&mut |color, count| {
        if usize::from(count) > left {
            valid = false;
            return;
        }
        let packed = panel_color(color);
        for _ in 0..count {
            bus.data(packed);
        }
        left -= usize::from(count);
    });
    if !valid || left != 0 {
        return Err(HalError::InvalidChannel);
    }
    bus.command(0x29);
    bus.delay_ms(20);
    if bus.register(0x0a) & 0x1c != 0x1c {
        return Err(HalError::ProtocolError);
    }
    // The fitted panel has a normally white background. Apply inversion
    // after display-on, before the BSP enables the backlight.
    bus.command(0x21);
    if bus.register(0x0d) & 0x20 == 0 {
        return Err(HalError::ProtocolError);
    }
    Ok(())
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
mod hardware {
    use super::*;
    use crate::{config_crl_crh, stm32f1xx_hal::pac, GpioPort::*, Stm32GpioPin};
    use core::ptr::{read_volatile, write_volatile};
    use cortex_m::asm::dsb;

    // With a 16-bit bus, FSMC A10 (PG0, LCD_RS) is CPU address bit 11.
    const COMMAND: *mut u16 = 0x6c00_07fe as *mut u16;
    const DATA: *mut u16 = 0x6c00_0800 as *mut u16;

    struct Port<'a> {
        fsmc: &'a mut pac::FSMC,
        cycles_per_ms: u32,
    }
    impl Bus for Port<'_> {
        #[inline]
        fn command(&mut self, cmd: u8) {
            unsafe { write_volatile(COMMAND, cmd.into()) }
        }
        #[inline]
        fn data(&mut self, value: u16) {
            unsafe { write_volatile(DATA, value) }
        }
        #[inline]
        fn read(&mut self) -> u8 {
            unsafe { read_volatile(DATA) as u8 }
        }
        fn delay_ms(&self, ms: u32) {
            cortex_m::asm::delay(self.cycles_per_ms * ms);
        }
    }
    impl Drop for Port<'_> {
        fn drop(&mut self) {
            dsb();
            cortex_m::interrupt::free(|_| {
                let _ = Stm32GpioPin::into_push_pull_output(G, 12, true);
            });
            self.fsmc.bcr4().modify(|_, w| w.mbken().disabled());
            dsb();
        }
    }

    /// Write a batch of rectangles without resetting, blanking or probing.
    ///
    /// # Safety
    /// A successful `show_ne4` must have configured the bus and panel. Keep
    /// those pins and timings intact and exclude concurrent FSMC accesses.
    pub unsafe fn update_ne4(
        fsmc: &mut pac::FSMC,
        draw: impl FnOnce(&mut Blit<'_>),
    ) -> Result<(), HalError> {
        if fsmc.bcr3().read().mbken().bit_is_set() || fsmc.bcr4().read().mbken().bit_is_set() {
            return Err(HalError::Busy);
        }
        // Animation batches only write. Keep the 7-clock address setup,
        // use 13 clocks for data, then restore the slower read/probe timing.
        let saved = fsmc.btr4().read().bits();
        fsmc.btr4().write(|w| w.bits(6 | (12 << 8) | (1 << 16)));
        fsmc.bcr4().modify(|_, w| w.mbken().enabled());
        dsb();
        // PG12 shares CRH with general-purpose pins. Only mask interrupts
        // for the register read/modify/write, never during pixel transfer.
        cortex_m::interrupt::free(|_| config_crl_crh(G, 12, 0b1011));
        let result = update(
            &mut Port {
                fsmc,
                cycles_per_ms: 0,
            },
            draw,
        );
        fsmc.btr4().write(|w| w.bits(saved));
        result
    }

    /// Paint a complete 480 x 320 RGB565 image as (color, length) runs.
    /// Leaves the controller refreshing its own GRAM and NE4 inactive.
    ///
    /// # Safety
    /// Caller owns PG12/NE4, PG0/RS, PD4/NOE, PD5/NWE and D0..D15.
    /// No other FSMC client may be active, including on PG10/NE3.
    pub unsafe fn show_ne4(
        fsmc: &mut pac::FSMC,
        hclk_hz: u32,
        landscape: u8,
        draw: impl FnOnce(&mut dyn FnMut(u16, u16)),
    ) -> Result<(), HalError> {
        if !matches!(hclk_hz, 8_000_000 | 72_000_000)
            || !matches!(landscape, 0x20 | 0x60 | 0xa0 | 0xe0)
        {
            return Err(HalError::Unsupported);
        }
        for port in [G, D, E] {
            port.require_clock()?;
        }
        let _ = Stm32GpioPin::into_push_pull_output(G, 10, true);
        let _ = Stm32GpioPin::into_push_pull_output(G, 12, true);
        let rcc = &*pac::RCC::ptr();
        rcc.ahbenr().modify(|_, w| w.fsmcen().set_bit());
        if rcc.ahbenr().read().fsmcen().bit_is_clear() {
            return Err(HalError::Unsupported);
        }
        fsmc.bcr4().modify(|_, w| w.mbken().disabled());
        for (port, pins) in [(D, 0xc733u16), (E, 0xff80), (G, 1)] {
            for pin in 0..16 {
                if pins & (1 << pin) != 0 {
                    config_crl_crh(port, pin, 0b1011);
                }
            }
        }
        // Mode A. At 72 MHz use 7 HCLK for address setup and 41 for data.
        fsmc.btr4().write(|w| w.bits(6 | (40 << 8) | (1 << 16)));
        fsmc.bcr4().write(|w| {
            w.mtyp()
                .sram()
                .mwid()
                .bits16()
                .muxen()
                .disabled()
                .faccen()
                .disabled()
                .waiten()
                .disabled()
                .wren()
                .enabled()
                .mbken()
                .enabled()
        });
        dsb();
        config_crl_crh(G, 12, 0b1011);
        let mut port = Port {
            fsmc,
            cycles_per_ms: hclk_hz / 1000,
        };
        show(&mut port, landscape, draw)
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
pub use hardware::{show_ne4, update_ne4};

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Panel {
        cmd: u8,
        pos: usize,
        windows: [[u8; 4]; 2],
        mode: u8,
        format: u8,
        pixels: usize,
        enabled: bool,
        inverted: bool,
        stuck: bool,
        missing: Option<u8>,
        patch: Option<[[u8; 4]; 2]>,
        last_pixel: u16,
    }

    impl Bus for Panel {
        fn command(&mut self, cmd: u8) {
            self.cmd = cmd;
            self.pos = 0;
            match cmd {
                0x01 => {
                    if self.windows == [[0; 4]; 2] {
                        self.windows = [[0, 0, 1, 0x3f], [0, 0, 1, 0xdf]];
                    }
                    self.enabled = false;
                    self.inverted = false;
                }
                0x29 => self.enabled = true,
                0x21 => {
                    assert!(self.enabled);
                    self.inverted = true;
                }
                _ => {}
            }
        }
        fn data(&mut self, value: u16) {
            match self.cmd {
                MADCTL => self.mode = value as u8 & 0xe0,
                COLMOD if !self.stuck => self.format = value as u8,
                0x2a | 0x2b => self.windows[(self.cmd - 0x2a) as usize][self.pos] = value as u8,
                0x2c => {
                    if self.enabled {
                        assert!(self.inverted);
                        self.patch = Some(self.windows);
                    } else {
                        assert_eq!(self.windows, [[0, 0, 1, 0xdf], [0, 0, 1, 0x3f]]);
                    }
                    assert_eq!(self.format, 0x55);
                    self.pixels += 1;
                    self.last_pixel = value;
                }
                _ => {}
            }
            self.pos += 1;
        }
        fn read(&mut self) -> u8 {
            if let Some(byte) = self.missing {
                return byte;
            }
            self.pos += 1;
            if self.pos == 1 {
                return 0xff;
            }
            match self.cmd {
                0x2a | 0x2b => self.windows[(self.cmd - 0x2a) as usize][self.pos - 2],
                0x0a if self.enabled => 0x1c,
                0x0b => self.mode,
                0x0c => self.format,
                0x0d if self.inverted => 0x20,
                _ => 0,
            }
        }
        fn delay_ms(&self, _: u32) {}
    }
    #[test]
    fn panel_uses_bgr565() {
        for (source, packed) in [
            (0xf800, 0x001f),
            (0x07e0, 0x07e0),
            (0x001f, 0xf800),
            (0x0884, 0x2081),
        ] {
            assert_eq!(panel_color(source), packed);
        }
    }

    #[test]
    fn missing_or_stuck_panel_does_not_receive_a_frame() {
        for byte in [0x00, 0xff, 0x2a] {
            let mut p = Panel {
                missing: Some(byte),
                ..Panel::default()
            };
            assert_eq!(show(&mut p, 0xe0, |_| panic!()), Err(HalError::NotAttached));
            assert!(!p.enabled);
        }
        let mut p = Panel {
            stuck: true,
            ..Panel::default()
        };
        assert_eq!(
            show(&mut p, 0xe0, |_| panic!()),
            Err(HalError::ProtocolError)
        );
        assert!(!p.enabled);
    }
    #[test]
    fn redraw_accepts_a_retained_landscape_window() {
        let mut panel = Panel::default();
        for mode in [0xe0, 0x60, 0xa0, 0xe0] {
            panel.pixels = 0;
            show(&mut panel, mode, |emit| {
                for _ in 0..320 {
                    emit(0xf800, 480);
                }
            })
            .unwrap();
            assert_eq!(panel.pixels, 480 * 320);
            assert_eq!(panel.mode, mode);
            assert!(panel.enabled && panel.inverted);
        }
    }

    #[test]
    fn patch_preserves_mode_inversion_and_full_window_for_reprobe() {
        let mut p = Panel::default();
        let fill = |span: &mut dyn FnMut(u16, u16)| {
            for _ in 0..320 {
                span(0, 480);
            }
        };
        show(&mut p, 0xe0, fill).unwrap();
        p.pixels = 0;
        update(&mut p, |blit| {
            blit(0, 0, 1, &[0xffff]);
            blit(478, 318, 2, &[0x1234, 0x5678, 0x9abc, 0xf800]);
        })
        .unwrap();
        assert_eq!(p.patch, Some([[1, 222, 1, 223], [1, 62, 1, 63]]));
        assert_eq!((p.pixels, p.last_pixel), (5, 0x001f));
        assert!(p.enabled && p.inverted && p.mode == 0xe0);
        assert_eq!(p.windows, [[0, 0, 1, 223], [0, 0, 1, 63]]);
        show(&mut p, 0x60, fill).unwrap();
    }

    #[test]
    fn invalid_patches_stop_the_batch_and_restore_both_axes() {
        let mut p = Panel {
            enabled: true,
            inverted: true,
            format: 0x55,
            ..Panel::default()
        };
        for (x, y, w, n) in [
            (0, 0, 0, 1),
            (2, 3, 1, 0),
            (0, 0, 2, 3),
            (479, 0, 2, 2),
            (1, 319, 1, 2),
            (u16::MAX, u16::MAX, 1, 1),
            (1, 1, u16::MAX, 2),
        ] {
            p.pixels = 0;
            assert_eq!(
                update(&mut p, |blit| {
                    blit(1, 2, 1, &[7]);
                    blit(x, y, w, &[0; 3][..n]);
                    blit(5, 6, 1, &[8]);
                }),
                Err(HalError::InvalidChannel)
            );
            assert_eq!(p.pixels, 1);
            assert_eq!(p.windows, [[0, 0, 1, 223], [0, 0, 1, 63]]);
        }
    }

    #[test]
    fn only_complete_landscape_frames_enable_the_display() {
        for rows in [319, 320, 321] {
            let mut p = Panel::default();
            let result = show(&mut p, 0xe0, |span| {
                for _ in 0..rows {
                    span(0x1234, 480)
                }
            });
            assert_eq!(p.mode, 0xe0);
            assert_eq!(result.is_ok(), rows == 320);
            assert_eq!(p.enabled, rows == 320);
            assert_eq!(p.inverted, rows == 320);
            assert_eq!(p.pixels, rows.min(320) * 480);
        }
    }
}
