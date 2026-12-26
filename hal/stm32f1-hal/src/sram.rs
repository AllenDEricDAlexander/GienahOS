//! Non-multiplexed 512K × 16 SRAM on FSMC NE3. The board may probe it
//! on request or initialize a volatile application-memory bank for the OS.
//! Kernel stacks and the system heap stay in internal SRAM.

pub const WORDS: usize = 512 * 1024;

use gienah_hal::HalError;

trait Words {
    fn read(&self, index: usize) -> u16;
    fn write(&mut self, index: usize, value: u16);
}

// Check every address line individually and both ends of the range. Patterns
// must be distinct across the sample, so stuck address lines cause a mismatch.
fn sample(memory: &mut impl Words) -> Result<(), HalError> {
    let index = |i: usize| match i {
        0 => 0,
        20 => (1 << 19) - 1,
        _ => 1 << (i - 1),
    };
    let saved: [u16; 21] = core::array::from_fn(|i| memory.read(index(i)));
    let mut valid = true;
    for mask in [0x55aa, 0xaa55] {
        for i in 0..saved.len() {
            memory.write(index(i), mask ^ i as u16);
        }
        for i in 0..saved.len() {
            valid &= memory.read(index(i)) == mask ^ i as u16;
        }
    }
    for (i, &value) in saved.iter().enumerate() {
        memory.write(index(i), value);
    }
    for (i, &value) in saved.iter().enumerate() {
        valid &= memory.read(index(i)) == value;
    }
    if valid {
        Ok(())
    } else {
        Err(HalError::ProtocolError)
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
mod hardware {
    use super::*;
    use crate::{config_crl_crh, stm32f1xx_hal::pac, GpioPort::*};

    struct Bank3;
    const BASE: usize = 0x6800_0000;

    impl Words for Bank3 {
        fn read(&self, index: usize) -> u16 {
            unsafe { core::ptr::read_volatile((BASE + 2 * index) as *const u16) }
        }
        fn write(&mut self, index: usize, value: u16) {
            unsafe { core::ptr::write_volatile((BASE + 2 * index) as *mut u16, value) }
        }
    }

    unsafe fn configure(fsmc: &mut pac::FSMC) -> Result<(), HalError> {
        for port in [D, E, F, G] {
            port.require_clock()?;
        }
        let rcc = &*pac::RCC::ptr();
        rcc.ahbenr().modify(|_, w| w.fsmcen().set_bit());
        if rcc.ahbenr().read().fsmcen().bit_is_clear() {
            return Err(HalError::Unsupported);
        }
        if fsmc.bcr4().read().mbken().bit_is_set() || fsmc.bcr3().read().mbken().bit_is_set() {
            return Err(HalError::Busy);
        }
        // Keep NE3 inactive until all address and data pins are configured.
        cortex_m::interrupt::free(|_| {
            let _ = crate::Stm32GpioPin::into_push_pull_output(G, 10, true);
            for (port, pins) in [
                (D, 0xff33u16), // D0..3/13..15, NOE, NWE, A16..18
                (E, 0xff83),    // NBL0/1 and D4..12
                (F, 0xf03f),    // A0..5, A6..9
                (G, 0x003f),    // A10..15
            ] {
                for pin in 0..16 {
                    if pins & (1 << pin) != 0 {
                        config_crl_crh(port, pin, 0b1011);
                    }
                }
            }
        });
        // AN2784, asynchronous mode 1. At HCLK <= 72 MHz leave at least
        // 27 ns of address setup and 69 ns of data access per operation.
        fsmc.btr3().write(|w| w.bits(2 | (5 << 8) | (1 << 16)));
        fsmc.bcr3().write(|w| {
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
                .disabled()
        });
        Ok(())
    }

    /// Reserve NE3 for one synchronous memory transaction. Keep NE4
    /// explicitly deselected throughout, just as during the original probe.
    struct BankLease<'a>(&'a mut pac::FSMC);

    impl<'a> BankLease<'a> {
        unsafe fn open(fsmc: &'a mut pac::FSMC) -> Result<Self, HalError> {
            if fsmc.bcr3().read().mbken().bit_is_set() || fsmc.bcr4().read().mbken().bit_is_set() {
                return Err(HalError::Busy);
            }
            fsmc.bcr3().modify(|_, w| w.mbken().enabled());
            cortex_m::asm::dsb();
            cortex_m::interrupt::free(|_| config_crl_crh(G, 10, 0b1011));
            cortex_m::asm::dsb();
            Ok(Self(fsmc))
        }
    }

    impl Drop for BankLease<'_> {
        fn drop(&mut self) {
            cortex_m::asm::dsb();
            cortex_m::interrupt::free(|_| {
                let _ = crate::Stm32GpioPin::into_push_pull_output(G, 10, true);
            });
            self.0.bcr3().modify(|_, w| w.mbken().disabled());
            cortex_m::asm::dsb();
        }
    }

    /// Probe 21 words and restore the original contents.
    ///
    /// # Safety
    /// Caller owns NE3, NBL0/1, NOE, NWE, A0..18 and D0..15. No other code
    /// may access the SRAM, and all other chips on the bus must be deselected.
    pub unsafe fn check_sram_ne3(fsmc: &mut pac::FSMC) -> Result<(), HalError> {
        configure(fsmc)?;
        let _lease = BankLease::open(fsmc)?;
        sample(&mut Bank3)
    }

    /// Initialize the validated bank as volatile OS memory at boot. Every
    /// word receives a known value before any application can borrow it.
    ///
    /// # Safety
    /// Same pin and bus ownership as `check_sram_ne3`. No existing SRAM
    /// allocation or retained data may be in use.
    pub unsafe fn initialize_sram_ne3(fsmc: &mut pac::FSMC) -> Result<(), HalError> {
        check_sram_ne3(fsmc)?;
        let _lease = BankLease::open(fsmc)?;
        for word in 0..WORDS {
            Bank3.write(word, 0);
        }
        Ok(())
    }

    /// Access a bounded word range while NE4 is disabled.
    ///
    /// # Safety
    /// The bank must have been initialized at boot. The caller owns the
    /// shared bus for the entire synchronous callback and must ensure
    /// exclusive access to the requested SRAM range. The address/data pin
    /// configuration must remain valid between transactions.
    pub unsafe fn with_sram_ne3(
        fsmc: &mut pac::FSMC,
        offset: usize,
        count: usize,
        access: &mut dyn FnMut(&mut [u16]),
    ) -> Result<(), HalError> {
        if count == 0 || offset > WORDS || count > WORDS - offset {
            return Err(HalError::InvalidChannel);
        }
        let _lease = BankLease::open(fsmc)?;
        let words = core::slice::from_raw_parts_mut((BASE + offset * 2) as *mut u16, count);
        access(words);
        Ok(())
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
pub use hardware::{check_sram_ne3, initialize_sram_ne3, with_sram_ne3};

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::{vec, vec::Vec};

    struct Model {
        data: Vec<u16>,
        mask: usize,
        stuck: u16,
    }
    impl Words for Model {
        fn read(&self, index: usize) -> u16 {
            self.data[index & self.mask] | self.stuck
        }
        fn write(&mut self, index: usize, value: u16) {
            self.data[index & self.mask] = value;
        }
    }

    #[test]
    fn detects_aliases_and_stuck_bits_and_restores_sample() {
        let mut ram = Model {
            data: vec![0x1234; 1 << 19],
            mask: usize::MAX,
            stuck: 0,
        };
        ram.data[1 << 18] = 0x4321;
        let original = ram.data.clone();
        assert_eq!(sample(&mut ram), Ok(()));
        assert_eq!(ram.data, original);
        ram.mask &= !(1 << 18);
        assert_eq!(sample(&mut ram), Err(HalError::ProtocolError));
        assert_eq!(ram.data, original);
        ram.mask = usize::MAX;
        ram.stuck = 1 << 12;
        assert_eq!(sample(&mut ram), Err(HalError::ProtocolError));
        assert!(ram
            .data
            .iter()
            .zip(&original)
            .all(|(a, b)| a & !ram.stuck == b & !ram.stuck));
    }
}
