//! STM32F103 high-density native SD memory bus, RM0008 §22.
//!
//! Single-block, 1-bit transfers use DMA2 channel 4, so a higher-priority
//! display task can preempt the storage task without overrunning the FIFO.
//! The card uses external 3.3 V power and pull-ups on CMD and DAT[3:0].

use gienah_hal::HalError;

const SECTOR_BYTES: u32 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardInfo {
    pub blocks: u32,
    pub high_capacity: bool,
    pub write_protected: bool,
}

impl CardInfo {
    fn from_csd(csd: [u32; 4], high_capacity: bool) -> Result<Self, HalError> {
        let blocks = match (csd[0] >> 30, high_capacity) {
            (1, true) => {
                let size = ((csd[1] & 0x3f) << 16) | (csd[2] >> 16);
                (u64::from(size) + 1) * 1024
            }
            (0, false) => {
                let read_len = (csd[1] >> 16) & 0xf;
                if !(9..=11).contains(&read_len) {
                    return Err(HalError::Unsupported);
                }
                let size = ((csd[1] & 0x3ff) << 2) | (csd[2] >> 30);
                let multiplier = ((csd[2] >> 15) & 7) + 2;
                ((u64::from(size) + 1) << (multiplier + read_len)) / u64::from(SECTOR_BYTES)
            }
            _ => return Err(HalError::Unsupported),
        };
        let blocks = u32::try_from(blocks).map_err(|_| HalError::Unsupported)?;
        if blocks == 0 || (!high_capacity && (blocks - 1).checked_mul(SECTOR_BYTES).is_none()) {
            return Err(HalError::Unsupported);
        }
        Ok(Self {
            blocks,
            high_capacity,
            write_protected: csd[3] & (3 << 12) != 0,
        })
    }

    fn address(self, block: u32) -> Result<u32, HalError> {
        if block >= self.blocks {
            return Err(HalError::InvalidChannel);
        }
        if self.high_capacity {
            Ok(block)
        } else {
            block
                .checked_mul(SECTOR_BYTES)
                .ok_or(HalError::InvalidChannel)
        }
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
mod hardware {
    use super::{CardInfo, SECTOR_BYTES};
    use crate::{config_crl_crh, reg_read, reg_write, GpioPort, Stm32Clock};
    use crate::{dma2::SdioChannel, stm32f1xx_hal::pac};
    use core::sync::atomic::{compiler_fence, Ordering};
    use gienah_hal::HalError;

    const RCC_AHBENR: usize = 0x4002_1014;
    const SDIO: usize = 0x4001_8000;
    const POWER: usize = SDIO;
    const CLKCR: usize = SDIO + 0x04;
    const ARG: usize = SDIO + 0x08;
    const CMD: usize = SDIO + 0x0c;
    const RESPCMD: usize = SDIO + 0x10;
    const RESP1: usize = SDIO + 0x14;
    const DTIMER: usize = SDIO + 0x24;
    const DLEN: usize = SDIO + 0x28;
    const DCTRL: usize = SDIO + 0x2c;
    const STA: usize = SDIO + 0x34;
    const ICR: usize = SDIO + 0x38;
    const MASK: usize = SDIO + 0x3c;
    const FIFO: usize = SDIO + 0x80;

    const CMD_CRC_FAIL: u32 = 1;
    const CMD_TIMEOUT: u32 = 1 << 2;
    const CMD_END: u32 = 1 << 6;
    const CMD_SENT: u32 = 1 << 7;
    const CMD_ACTIVE: u32 = 1 << 11;
    const CMD_FLAGS: u32 = CMD_CRC_FAIL | CMD_TIMEOUT | CMD_END | CMD_SENT;
    const DATA_TIMEOUT: u32 = 1 << 3;
    const DATA_ERRORS: u32 = (1 << 1) | DATA_TIMEOUT | (1 << 4) | (1 << 5) | (1 << 9);
    const DATA_END: u32 = 1 << 8;
    const DATA_BLOCK_END: u32 = 1 << 10;
    const RX_DATA_AVAILABLE: u32 = 1 << 21;
    const CLEAR_FLAGS: u32 = CMD_FLAGS | DATA_ERRORS | DATA_END | DATA_BLOCK_END;

    const DMA2: usize = 0x4002_0400;
    const DMA_ISR: usize = DMA2;
    const DMA_IFCR: usize = DMA2 + 0x04;
    const DMA_CCR4: usize = DMA2 + 0x44;
    const DMA_CNDTR4: usize = DMA2 + 0x48;
    const DMA_CPAR4: usize = DMA2 + 0x4c;
    const DMA_CMAR4: usize = DMA2 + 0x50;
    const DMA_FLAGS4: u32 = 0xf << 12;
    const DMA_TCIF4: u32 = 1 << 13;
    const DMA_TEIF4: u32 = 1 << 15;
    // Word-aligned memory/peripheral width, memory increment, high priority.
    const DMA_CONFIG: u32 = (2 << 12) | (2 << 10) | (2 << 8) | (1 << 7);

    const CLOCK_ENABLE: u32 = 1 << 8;
    const INIT_CLOCK: u32 = CLOCK_ENABLE | 178; // <=400 kHz at 72 MHz SDIOCLK
    const DATA_CLOCK: u32 = CLOCK_ENABLE | 6; // <=9 MHz, no high speed mode
    const R1_ERRORS: u32 = 0xfdff_e008 | (1 << 25); // include CARD_IS_LOCKED
    const VOLTAGE_WINDOW: u32 = 0x00ff_8000; // 2.7–3.6 V, no UHS voltage switch

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Response {
        None,
        Short,
        Long,
        Ocr,
    }

    pub struct Stm32Sdio {
        _sdio: pac::SDIO,
        _dma2: SdioChannel,
        // Stable, word-aligned SRAM storage; DMA is quiescent when a method returns.
        scratch: &'static mut [u32; 128],
        clock: Stm32Clock,
        now_ms: fn() -> u32,
        delay_ms: fn(u32),
        info: Option<CardInfo>,
        rca: u32,
        powered: bool,
    }

    impl Stm32Sdio {
        /// Takes exclusive ownership. Wiring and card clock are configured only
        /// by `initialize`, after the OS scheduler has started. Both timing
        /// callbacks must use milliseconds and continue advancing during I/O.
        pub fn new(
            sdio: pac::SDIO,
            dma2: impl Into<SdioChannel>,
            clock: Stm32Clock,
            scratch: &'static mut [u32; 128],
            now_ms: fn() -> u32,
            delay_ms: fn(u32),
        ) -> Self {
            Self {
                _sdio: sdio,
                _dma2: dma2.into(),
                scratch,
                clock,
                now_ms,
                delay_ms,
                info: None,
                rca: 0,
                powered: false,
            }
        }

        fn expired(&self, start: u32, ms: u32) -> bool {
            (self.now_ms)().wrapping_sub(start) >= ms
        }

        pub fn initialize(&mut self) -> Result<CardInfo, HalError> {
            if self.clock.sysclk_hz != 72_000_000 {
                return Err(HalError::Unsupported);
            }
            self.shutdown();
            unsafe {
                cortex_m::interrupt::free(|_| {
                    reg_write(RCC_AHBENR, reg_read(RCC_AHBENR) | (1 << 10) | (1 << 1));
                    let _ = reg_read(RCC_AHBENR);
                });
                // PC8 = D0, PC12 = CK, PD2 = CMD. PC9..11 stay as inputs
                // with pull-up, so no bus-width negotiation is required.
                config_crl_crh(GpioPort::C, 8, 0b1011);
                config_crl_crh(GpioPort::C, 12, 0b1011);
                config_crl_crh(GpioPort::D, 2, 0b1011);
            }
            for pin in 9..=11 {
                crate::Stm32GpioPin::into_input(GpioPort::C, pin, true);
            }
            self.powered = true;
            unsafe {
                reg_write(DCTRL, 0);
                reg_write(MASK, 0);
                reg_write(ICR, CLEAR_FLAGS);
                reg_write(CLKCR, INIT_CLOCK & !CLOCK_ENABLE);
                reg_write(POWER, 3);
                reg_write(CLKCR, INIT_CLOCK);
            }
            // At least 74 initial clock pulses after stable supply. SDIOCLK
            // has no power-save gating, and the delay leaves the UI runnable.
            (self.delay_ms)(10);
            let result = self.identify();
            match result {
                Ok(info) => {
                    self.info = Some(info);
                    Ok(info)
                }
                Err(error) => {
                    self.shutdown();
                    Err(error)
                }
            }
        }

        /// Stop driving the card. Always call after a command session, including
        /// on errors, so a newly inserted card is re-identified on the next one.
        pub fn shutdown(&mut self) {
            if self.powered {
                self.stop_data();
                unsafe {
                    reg_write(CMD, 0);
                    reg_write(CLKCR, 0);
                    reg_write(POWER, 0);
                    reg_write(ICR, CLEAR_FLAGS);
                }
            }
            self.powered = false;
            self.info = None;
            self.rca = 0;
        }

        fn command(&self, command: u8, arg: u32, response: Response) -> Result<[u32; 4], HalError> {
            let wait = match response {
                Response::None => 0,
                Response::Short | Response::Ocr => 1,
                Response::Long => 3,
            };
            unsafe {
                reg_write(ICR, CMD_FLAGS);
                reg_write(ARG, arg);
                reg_write(CMD, u32::from(command) | (wait << 6) | (1 << 10));
            }
            let start = (self.now_ms)();
            loop {
                let status = unsafe { reg_read(STA) };
                if status & CMD_TIMEOUT != 0 {
                    return Err(HalError::BusNack);
                }
                if status & CMD_ACTIVE == 0 {
                    if response == Response::None && status & CMD_SENT != 0 {
                        return Ok([0; 4]);
                    }
                    if status & CMD_CRC_FAIL != 0 && response != Response::Ocr {
                        return Err(HalError::ProtocolError);
                    }
                    if status & CMD_END != 0
                        || (response == Response::Ocr && status & CMD_CRC_FAIL != 0)
                    {
                        if response == Response::Short
                            && unsafe { reg_read(RESPCMD) } & 0x3f != u32::from(command)
                        {
                            return Err(HalError::ProtocolError);
                        }
                        return Ok(core::array::from_fn(|i| unsafe { reg_read(RESP1 + 4 * i) }));
                    }
                }
                if self.expired(start, 100) {
                    return Err(HalError::Timeout);
                }
                (self.delay_ms)(1);
            }
        }

        fn r1(&self, command: u8, arg: u32) -> Result<u32, HalError> {
            let value = self.command(command, arg, Response::Short)?[0];
            if value & R1_ERRORS != 0 {
                return Err(HalError::ProtocolError);
            }
            Ok(value)
        }

        fn identify(&mut self) -> Result<CardInfo, HalError> {
            self.command(0, 0, Response::None)?;
            let version2 = match self.command(8, 0x1aa, Response::Short) {
                Ok(response) if response[0] & 0xfff == 0x1aa => true,
                Err(HalError::BusNack) => false, // legacy SDSC
                Ok(_) => return Err(HalError::Unsupported),
                Err(e) => return Err(e),
            };
            let start = (self.now_ms)();
            let high_capacity = loop {
                if self.r1(55, 0)? & (1 << 5) == 0 {
                    return Err(HalError::Unsupported);
                }
                let arg = VOLTAGE_WINDOW | if version2 { 1 << 30 } else { 0 };
                let ocr = self.command(41, arg, Response::Ocr)?[0];
                if ocr & VOLTAGE_WINDOW == 0 {
                    return Err(HalError::Unsupported);
                }
                if ocr & (1 << 31) != 0 {
                    break ocr & (1 << 30) != 0;
                }
                if self.expired(start, 1500) {
                    return Err(HalError::Timeout);
                }
                (self.delay_ms)(10);
            };
            self.command(2, 0, Response::Long)?; // CID
            let r6 = self.command(3, 0, Response::Short)?[0];
            self.rca = r6 & 0xffff_0000;
            if self.rca == 0 || r6 & 0xe000 != 0 {
                return Err(HalError::ProtocolError);
            }
            let csd = self.command(9, self.rca, Response::Long)?;
            let info = CardInfo::from_csd(csd, high_capacity)?;
            self.r1(7, self.rca)?;
            self.wait_ready()?;
            if !high_capacity {
                self.r1(16, SECTOR_BYTES)?;
            }
            unsafe { reg_write(CLKCR, DATA_CLOCK) };
            Ok(info)
        }

        fn wait_ready(&self) -> Result<(), HalError> {
            let start = (self.now_ms)();
            loop {
                let status = self.r1(13, self.rca)?;
                if (status >> 9) & 0xf == 4 && status & (1 << 8) != 0 {
                    return Ok(()); // TRAN and READY_FOR_DATA
                }
                if self.expired(start, 750) {
                    return Err(HalError::Timeout);
                }
                (self.delay_ms)(1);
            }
        }

        fn stop_data(&mut self) {
            // Disable both ends before releasing the DMA buffer. Drain residual
            // receive words following a failed transfer.
            unsafe {
                reg_write(DCTRL, 0);
                reg_write(DMA_CCR4, 0);
                cortex_m::asm::dmb();
                for _ in 0..32 {
                    if reg_read(STA) & RX_DATA_AVAILABLE == 0 {
                        break;
                    }
                    let _ = reg_read(FIFO);
                }
                reg_write(DMA_IFCR, DMA_FLAGS4);
                reg_write(ICR, DATA_ERRORS | DATA_END | DATA_BLOCK_END);
            }
            compiler_fence(Ordering::Acquire);
        }

        fn start_data(&mut self, read: bool) {
            compiler_fence(Ordering::Release);
            cortex_m::asm::dmb();
            unsafe {
                reg_write(DMA_IFCR, DMA_FLAGS4);
                reg_write(DMA_CPAR4, FIFO as u32);
                reg_write(DMA_CMAR4, self.scratch.as_mut_ptr() as u32);
                reg_write(DMA_CNDTR4, SECTOR_BYTES / 4);
                reg_write(DMA_CCR4, DMA_CONFIG | if read { 1 } else { (1 << 4) | 1 });
                reg_write(DTIMER, 9_000_000); // one second at maximum selected rate
                reg_write(DLEN, SECTOR_BYTES);
                // DBLOCKSIZE=9, DMAEN, DTDIR, DTEN. Block mode, 1-bit bus.
                reg_write(DCTRL, (9 << 4) | (1 << 3) | if read { 3 } else { 1 });
            }
        }

        fn wait_data(&self) -> Result<(), HalError> {
            let start = (self.now_ms)();
            loop {
                let status = unsafe { reg_read(STA) };
                let dma = unsafe { reg_read(DMA_ISR) };
                if status & DATA_TIMEOUT != 0 {
                    return Err(HalError::Timeout);
                }
                if status & DATA_ERRORS != 0 || dma & DMA_TEIF4 != 0 {
                    return Err(HalError::ProtocolError);
                }
                if status & (DATA_END | DATA_BLOCK_END) == DATA_END | DATA_BLOCK_END
                    && dma & DMA_TCIF4 != 0
                    && unsafe { reg_read(DMA_CNDTR4) } == 0
                {
                    return Ok(());
                }
                if self.expired(start, 750) {
                    return Err(HalError::Timeout);
                }
                (self.delay_ms)(1);
            }
        }

        fn transfer(&mut self, addr: u32, read: bool) -> Result<(), HalError> {
            self.stop_data();
            let result = if read {
                // Arm the receive DPSM and DMA before CMD17 so the first
                // data word cannot arrive before its consumer is ready.
                self.start_data(true);
                self.r1(17, addr).and_then(|_| self.wait_data())
            } else {
                self.r1(24, addr).and_then(|_| {
                    self.start_data(false);
                    self.wait_data()
                })
            };
            self.stop_data();
            match result.and_then(|_| self.wait_ready()) {
                Ok(()) => Ok(()),
                Err(error) => {
                    self.shutdown();
                    Err(error)
                }
            }
        }

        pub fn read_block(&mut self, block: u32, bytes: &mut [u8; 512]) -> Result<(), HalError> {
            let addr = self.info.ok_or(HalError::NotAttached)?.address(block)?;
            self.transfer(addr, true)?;
            for (word, output) in self.scratch.iter().zip(bytes.chunks_exact_mut(4)) {
                output.copy_from_slice(&word.to_le_bytes());
            }
            Ok(())
        }

        pub fn write_block(&mut self, block: u32, bytes: &[u8; 512]) -> Result<(), HalError> {
            let info = self.info.ok_or(HalError::NotAttached)?;
            if info.write_protected {
                return Err(HalError::Unsupported);
            }
            let addr = info.address(block)?;
            for (word, input) in self.scratch.iter_mut().zip(bytes.chunks_exact(4)) {
                *word = u32::from_le_bytes([input[0], input[1], input[2], input[3]]);
            }
            self.transfer(addr, false)
        }
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
pub use hardware::Stm32Sdio;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csd_v2_capacity_and_direct_block_addresses() {
        let info = CardInfo::from_csd([1 << 30, 0, 0x3fff << 16, 0], true).unwrap();
        assert_eq!(info.blocks, 16_777_216); // 8 GiB
        assert_eq!(info.address(17), Ok(17));
        assert_eq!(info.address(info.blocks), Err(HalError::InvalidChannel));
    }

    #[test]
    fn csd_v1_capacity_and_byte_addresses() {
        let csd = [0, (9 << 16) | 0x3ff, (3 << 30) | (6 << 15), 1 << 13];
        let info = CardInfo::from_csd(csd, false).unwrap();
        assert_eq!(info.blocks, 1_048_576);
        assert_eq!(info.address(17), Ok(17 * 512));
        assert!(info.write_protected);
    }

    #[test]
    fn reject_inconsistent_csd_and_unrepresentable_capacity() {
        assert_eq!(CardInfo::from_csd([0; 4], true), Err(HalError::Unsupported));
        assert_eq!(
            CardInfo::from_csd([1 << 30, 0x3f, 0xffff << 16, 0], true),
            Err(HalError::Unsupported)
        );
    }
}
