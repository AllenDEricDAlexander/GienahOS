//! W25Q128 and GD25Q128 3.3 V SPI NOR, with opt-in file and diagnostic partitions.
//!
//! Uses the common 24-bit SPI instructions (mode 0). The board must
//! supply a dedicated chip select and a bus running at no more than 18 MHz.

use gienah_hal::{FlashStorage, HalError, OutputPin, SpiBus};

const WINBOND: [u8; 3] = [0xef, 0x40, 0x18];
const GIGADEVICE: [u8; 3] = [0xc8, 0x40, 0x18];
const CAPACITY: u32 = 16 * 1024 * 1024;
const SECTOR_BYTES: u32 = 4096;
const PAGE_BYTES: u32 = 256;
const FILE_A: u32 = CAPACITY - 2 * SECTOR_BYTES;
const FILE_B: u32 = CAPACITY - SECTOR_BYTES;

const READ_ID: u8 = 0x9f;
const READ_STATUS: u8 = 0x05;
const READ: u8 = 0x03;
const WRITE_ENABLE: u8 = 0x06;
const WRITE_DISABLE: u8 = 0x04;
const PAGE_PROGRAM: u8 = 0x02;
const SECTOR_ERASE: u8 = 0x20;

const BUSY: u8 = 1;
const WEL: u8 = 2;
// Each poll consumes at least 16 SPI clocks. At 18 MHz this allows over
// 0.5 s, covering the 4 KiB sector erase time of both supported families.
const READY_POLLS: u32 = 600_000;

pub struct SpiNor128<S, C> {
    spi: S,
    cs: C,
    jedec: Option<[u8; 3]>,
    files_enabled: bool,
    log_start: u32,
}

pub type W25q128<S, C> = SpiNor128<S, C>;

impl<S: SpiBus, C: OutputPin> SpiNor128<S, C> {
    pub fn new(spi: S, mut cs: C) -> Self {
        cs.set_high();
        Self {
            spi,
            cs,
            jedec: None,
            files_enabled: false,
            log_start: FILE_A,
        }
    }

    /// Identify the chip without programming or clearing any protection.
    /// A failed re-probe makes the medium unavailable until another succeeds.
    pub fn probe(&mut self) -> Result<[u8; 3], HalError> {
        self.jedec = None;
        let mut id = [0u8; 3];
        self.transaction(|spi| {
            spi.write(&[READ_ID])?;
            spi.transfer_in_place(&mut id)
        })?;
        self.jedec = Some(id);
        if self.model().is_none() {
            return Err(if id == [0xff; 3] || id == [0; 3] {
                HalError::NotAttached
            } else {
                HalError::Unsupported
            });
        }
        Ok(id)
    }

    /// Keep an unknown ID for diagnostics, without enabling access to that chip.
    pub fn jedec_id(&self) -> Option<[u8; 3]> {
        self.jedec
    }

    pub fn model(&self) -> Option<&'static str> {
        match self.jedec {
            Some(WINBOND) => Some("W25Q128"),
            Some(GIGADEVICE) => Some("GD25Q128"),
            _ => None,
        }
    }

    /// Allow writes to the final two 4 KiB sectors. Hardware protection
    /// settings are left intact. The rest of the chip remains read-only.
    pub fn enable_files(&mut self) {
        self.files_enabled = true;
    }

    /// Reserve the sectors immediately before the snapshots for a log.
    /// The board must explicitly select this layout. No automatic formatting.
    pub fn enable_log(&mut self, sectors: u8) -> Result<(), HalError> {
        if !self.files_enabled || !(2..=16).contains(&sectors) {
            return Err(HalError::InvalidChannel);
        }
        self.log_start = FILE_A - u32::from(sectors) * SECTOR_BYTES;
        Ok(())
    }

    fn transaction<T>(
        &mut self,
        f: impl FnOnce(&mut S) -> Result<T, HalError>,
    ) -> Result<T, HalError> {
        self.cs.set_low();
        let result = f(&mut self.spi);
        self.cs.set_high();
        result
    }

    fn command(&mut self, opcode: u8) -> Result<(), HalError> {
        self.transaction(|spi| spi.write(&[opcode]))
    }

    fn status(&mut self) -> Result<u8, HalError> {
        let mut status = [0u8];
        self.transaction(|spi| {
            spi.write(&[READ_STATUS])?;
            spi.transfer_in_place(&mut status)
        })?;
        Ok(status[0])
    }

    fn wait_ready(&mut self) -> Result<u8, HalError> {
        for _ in 0..READY_POLLS {
            let status = self.status()?;
            if status & BUSY == 0 {
                return Ok(status);
            }
        }
        Err(HalError::Timeout)
    }

    fn check_range(&self, offset: u32, len: usize) -> Result<(), HalError> {
        if self.model().is_none() {
            return Err(HalError::NotAttached);
        }
        let len = u32::try_from(len).map_err(|_| HalError::InvalidChannel)?;
        if !offset.checked_add(len).is_some_and(|end| end <= CAPACITY) {
            return Err(HalError::InvalidChannel);
        }
        Ok(())
    }

    fn check_writable(&self, offset: u32, len: usize) -> Result<(), HalError> {
        self.check_range(offset, len)?;
        if !self.files_enabled
            || offset < self.log_start
            || (offset < FILE_A && len > (FILE_A - offset) as usize)
        {
            return Err(HalError::Unsupported);
        }
        Ok(())
    }

    fn addressed(opcode: u8, offset: u32) -> [u8; 4] {
        [
            opcode,
            (offset >> 16) as u8,
            (offset >> 8) as u8,
            offset as u8,
        ]
    }

    fn read_ready(&mut self, offset: u32, data: &mut [u8]) -> Result<(), HalError> {
        data.fill(0);
        self.transaction(|spi| {
            spi.write(&Self::addressed(READ, offset))?;
            spi.transfer_in_place(data)
        })
    }

    fn mutate(&mut self, opcode: u8, offset: u32, data: &[u8]) -> Result<(), HalError> {
        self.wait_ready()?;
        let result = (|| {
            self.command(WRITE_ENABLE)?;
            if self.status()? & (BUSY | WEL) != WEL {
                return Err(HalError::ProtocolError);
            }
            self.transaction(|spi| {
                spi.write(&Self::addressed(opcode, offset))?;
                if !data.is_empty() {
                    spi.write(data)?;
                }
                Ok(())
            })?;
            if self.wait_ready()? & WEL != 0 {
                // An ignored/protected write may leave WEL set.
                return Err(HalError::ProtocolError);
            }
            Ok(())
        })();

        if result.is_err() {
            // Best effort: remove any volatile write-enable latch after a
            // rejected or interrupted command. Never alter protection bits.
            let _ = self.command(WRITE_DISABLE);
        }
        result
    }
}

impl<S: SpiBus, C: OutputPin> FlashStorage for SpiNor128<S, C> {
    fn driver_name(&self) -> &'static str {
        self.model().unwrap_or("SPI NOR")
    }

    fn sector_size(&self) -> u32 {
        SECTOR_BYTES
    }

    fn flash_capacity_bytes(&self) -> u32 {
        CAPACITY
    }

    fn config_sector_offsets(&self) -> (u32, u32) {
        (0, 0)
    }

    fn ota_region(&self) -> (u32, u32) {
        (0, 0)
    }

    fn file_sectors(&self) -> Option<(u32, u32)> {
        (self.model().is_some() && self.files_enabled).then_some((FILE_A, FILE_B))
    }

    fn log_region(&self) -> Option<(u32, u32)> {
        (self.model().is_some() && self.log_start < FILE_A)
            .then_some((self.log_start, FILE_A - self.log_start))
    }

    fn read(&mut self, offset: u32, data: &mut [u8]) -> Result<(), HalError> {
        self.check_range(offset, data.len())?;
        if data.is_empty() {
            return Ok(());
        }
        self.wait_ready()?;
        self.read_ready(offset, data)
    }

    fn erase_sector(&mut self, offset: u32) -> Result<(), HalError> {
        self.check_writable(offset, SECTOR_BYTES as usize)?;
        if offset % SECTOR_BYTES != 0 {
            return Err(HalError::InvalidChannel);
        }
        self.mutate(SECTOR_ERASE, offset, &[])?;
        // A protected erase may be ignored by the chip. Check the result,
        // even when the status register has gone back to its idle state.
        let mut buf = [0u8; 64];
        for pos in (0..SECTOR_BYTES).step_by(buf.len()) {
            self.read_ready(offset + pos, &mut buf)?;
            if buf.iter().any(|&byte| byte != 0xff) {
                return Err(HalError::ProtocolError);
            }
        }
        Ok(())
    }

    fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), HalError> {
        self.check_writable(offset, data.len())?;
        if data.is_empty() {
            return Ok(());
        }

        // Reject any requested 0-to-1 transition before changing a page.
        self.wait_ready()?;
        let mut buf = [0u8; 64];
        for (index, chunk) in data.chunks(buf.len()).enumerate() {
            self.read_ready(offset + (index * buf.len()) as u32, &mut buf[..chunk.len()])?;
            if buf.iter().zip(chunk).any(|(old, new)| old & new != *new) {
                return Err(HalError::ProtocolError);
            }
        }

        let mut pos = offset;
        let mut remaining = data;
        while !remaining.is_empty() {
            // Let no program command wrap across a 256-byte page boundary.
            let len = remaining
                .len()
                .min((PAGE_BYTES - pos % PAGE_BYTES) as usize);
            let (page, rest) = remaining.split_at(len);
            self.mutate(PAGE_PROGRAM, pos, page)?;
            for (index, chunk) in page.chunks(buf.len()).enumerate() {
                self.read_ready(pos + (index * buf.len()) as u32, &mut buf[..chunk.len()])?;
                if buf[..chunk.len()] != *chunk {
                    return Err(HalError::ProtocolError);
                }
            }
            remaining = rest;
            pos += len as u32;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use self::std::{cell::RefCell, rc::Rc, vec::Vec};
    use super::*;

    struct Chip {
        id: [u8; 3],
        cs_high: bool,
        memory: [u8; (2 * SECTOR_BYTES) as usize],
        tx: Vec<u8>,
        programs: Vec<(u32, usize)>,
        erases: Vec<u32>,
        write_enables: usize,
        wel: bool,
        busy_reads: u32,
        busy_after_mutation: u32,
        ignore_wren: bool,
        protect_media: bool,
        retain_wel_when_protected: bool,
        fail_on: Option<u8>,
        read_count: usize,
    }

    impl Chip {
        fn new() -> Self {
            Self {
                id: WINBOND,
                cs_high: false,
                memory: [0xff; (2 * SECTOR_BYTES) as usize],
                tx: Vec::new(),
                programs: Vec::new(),
                erases: Vec::new(),
                write_enables: 0,
                wel: false,
                busy_reads: 0,
                busy_after_mutation: 2,
                ignore_wren: false,
                protect_media: false,
                retain_wel_when_protected: false,
                fail_on: None,
                read_count: 0,
            }
        }

        fn offset(&self) -> u32 {
            u32::from_be_bytes([0, self.tx[1], self.tx[2], self.tx[3]])
        }

        fn complete(&mut self) {
            match self.tx.first().copied() {
                Some(WRITE_ENABLE) => {
                    assert_eq!(self.busy_reads, 0);
                    self.write_enables += 1;
                    self.wel = !self.ignore_wren;
                }
                Some(WRITE_DISABLE) => {
                    if self.busy_reads == 0 {
                        self.wel = false;
                    }
                }
                Some(PAGE_PROGRAM | SECTOR_ERASE) => {
                    assert!(self.wel);
                    assert_eq!(self.busy_reads, 0);
                    let offset = self.offset();
                    if self.protect_media {
                        if !self.retain_wel_when_protected {
                            self.wel = false;
                        }
                        return;
                    }
                    let start = (offset - FILE_A) as usize;
                    if self.tx[0] == PAGE_PROGRAM {
                        let data = &self.tx[4..];
                        assert!(!data.is_empty());
                        assert!(data.len() <= (PAGE_BYTES - offset % PAGE_BYTES) as usize);
                        self.programs.push((offset, data.len()));
                        for (cell, byte) in self.memory[start..].iter_mut().zip(data) {
                            *cell &= *byte;
                        }
                    } else {
                        assert_eq!(self.tx.len(), 4);
                        assert_eq!(offset % SECTOR_BYTES, 0);
                        self.erases.push(offset);
                        self.memory[start..start + SECTOR_BYTES as usize].fill(0xff);
                    }
                    self.wel = false;
                    self.busy_reads = self.busy_after_mutation;
                }
                _ => {}
            }
        }
    }

    struct FakeSpi(Rc<RefCell<Chip>>);
    struct FakeCs(Rc<RefCell<Chip>>);

    impl OutputPin for FakeCs {
        fn set_low(&mut self) {
            let mut chip = self.0.borrow_mut();
            assert!(chip.cs_high);
            chip.cs_high = false;
            chip.tx.clear();
        }

        fn set_high(&mut self) {
            let mut chip = self.0.borrow_mut();
            if !chip.cs_high {
                chip.complete();
            }
            chip.cs_high = true;
        }
    }

    impl SpiBus for FakeSpi {
        fn write(&mut self, bytes: &[u8]) -> Result<(), HalError> {
            let mut chip = self.0.borrow_mut();
            assert!(!chip.cs_high);
            if chip.fail_on == bytes.first().copied() && chip.tx.is_empty() {
                return Err(HalError::Timeout);
            }
            chip.tx.extend_from_slice(bytes);
            Ok(())
        }

        fn transfer_in_place(&mut self, data: &mut [u8]) -> Result<(), HalError> {
            let mut chip = self.0.borrow_mut();
            assert!(!chip.cs_high);
            match chip.tx[0] {
                READ_ID => {
                    assert_eq!(chip.tx.len(), 1);
                    data.copy_from_slice(&chip.id);
                }
                READ_STATUS => {
                    assert_eq!(chip.tx.len(), 1);
                    assert_eq!(data.len(), 1);
                    data[0] = if chip.wel { WEL } else { 0 };
                    if chip.busy_reads > 0 {
                        data[0] |= BUSY;
                        chip.busy_reads -= 1;
                    }
                }
                READ => {
                    assert_eq!(chip.tx.len(), 4);
                    assert_eq!(chip.busy_reads, 0);
                    let offset = chip.offset();
                    chip.read_count += 1;
                    for (pos, byte) in data.iter_mut().enumerate() {
                        let address = offset + pos as u32;
                        *byte = if address >= FILE_A {
                            chip.memory[(address - FILE_A) as usize]
                        } else {
                            0xab
                        };
                    }
                }
                _ => panic!("Unexpected SPI read"),
            }
            Ok(())
        }
    }

    fn device() -> (W25q128<FakeSpi, FakeCs>, Rc<RefCell<Chip>>) {
        let state = Rc::new(RefCell::new(Chip::new()));
        let flash = W25q128::new(FakeSpi(state.clone()), FakeCs(state.clone()));
        assert!(state.borrow().cs_high);
        (flash, state)
    }

    #[test]
    fn log_requires_board_opt_in_and_cannot_cross_into_snapshots() {
        let (mut flash, state) = device();
        state.borrow_mut().id = GIGADEVICE;
        flash.probe().unwrap();
        assert!(flash.enable_log(16).is_err());
        flash.enable_files();
        assert_eq!(flash.log_region(), None);
        for n in [0, 1, 17, 255] {
            assert!(flash.enable_log(n).is_err());
        }
        flash.enable_log(16).unwrap();
        assert_eq!(flash.log_region(), Some((0xfee000, 65536)));
        assert_eq!(flash.file_sectors(), Some((FILE_A, FILE_B)));
        assert_eq!(flash.write(0xfedfff, &[1]), Err(HalError::Unsupported));
        assert_eq!(flash.write(FILE_A - 1, &[1, 2]), Err(HalError::Unsupported));
        assert_eq!(flash.erase_sector(0xfed000), Err(HalError::Unsupported));
        assert_eq!(state.borrow().write_enables, 0);
    }

    #[test]
    fn probe_is_read_only_and_requires_matching_id() {
        let (mut flash, state) = device();
        assert_eq!(flash.read(0, &mut [0]), Err(HalError::NotAttached));
        assert_eq!(flash.write(FILE_A, &[0]), Err(HalError::NotAttached));
        assert_eq!(flash.erase_sector(FILE_B), Err(HalError::NotAttached));
        state.borrow_mut().id = [0xff; 3];
        assert_eq!(flash.probe(), Err(HalError::NotAttached));
        state.borrow_mut().id = [0xef, 0x40, 0x17];
        assert_eq!(flash.probe(), Err(HalError::Unsupported));
        state.borrow_mut().id = WINBOND;
        assert_eq!(flash.probe(), Ok(WINBOND));
        assert_eq!(flash.driver_name(), "W25Q128");
        assert_eq!(flash.flash_capacity_bytes(), CAPACITY);
        assert_eq!(flash.sector_size(), SECTOR_BYTES);
        assert_eq!(flash.config_sector_offsets(), (0, 0));
        assert_eq!(flash.ota_region(), (0, 0));
        assert_eq!(flash.file_sectors(), None);
        let mut data = [0; 4];
        flash.read(0, &mut data).unwrap();
        assert_eq!(data, [0xab; 4]);
        assert_eq!(flash.write(FILE_A, &[0]), Err(HalError::Unsupported));
        assert_eq!(flash.erase_sector(FILE_B), Err(HalError::Unsupported));
        flash.enable_files();
        assert_eq!(flash.file_sectors(), Some((FILE_A, FILE_B)));
        state.borrow_mut().id = [0; 3];
        assert_eq!(flash.probe(), Err(HalError::NotAttached));
        assert_eq!(flash.file_sectors(), None);
        assert_eq!(flash.read(0, &mut data), Err(HalError::NotAttached));
        assert_eq!(state.borrow().write_enables, 0);
        assert!(state.borrow().cs_high);
    }

    #[test]
    fn gd25q128_uses_the_same_layout_and_rejects_other_parts() {
        let (mut flash, state) = device();
        state.borrow_mut().id = [0xc8, 0x40, 0x18];
        assert_eq!(flash.probe(), Ok(GIGADEVICE));
        assert_eq!(flash.driver_name(), "GD25Q128");
        assert_eq!(flash.flash_capacity_bytes(), 16 * 1024 * 1024);
        assert_eq!(flash.file_sectors(), None);
        assert_eq!(flash.write(FILE_A, &[0]), Err(HalError::Unsupported));
        assert_eq!(flash.erase_sector(FILE_A), Err(HalError::Unsupported));
        assert_eq!(state.borrow().write_enables, 0);
        flash.enable_files();
        assert_eq!(flash.file_sectors(), Some((0xffe000, 0xfff000)));
        flash.write(FILE_B - 1, &[0x12, 0x34]).unwrap();
        let mut read = [0; 2];
        flash.read(FILE_B - 1, &mut read).unwrap();
        assert_eq!(read, [0x12, 0x34]);
        flash.erase_sector(FILE_B).unwrap();
        flash.read(FILE_B - 1, &mut read).unwrap();
        assert_eq!(read, [0x12, 0xff]);
        let writes = state.borrow().write_enables;
        for id in [[0xc8, 0x40, 0x17], [0xc8, 0x60, 0x18], [0x12, 0x40, 0x18]] {
            state.borrow_mut().id = id;
            assert_eq!(flash.probe(), Err(HalError::Unsupported));
            assert_eq!(flash.jedec_id(), Some(id));
            assert_eq!(flash.model(), None);
            assert_eq!(flash.file_sectors(), None);
            assert_eq!(flash.write(FILE_A, &[0]), Err(HalError::NotAttached));
        }
        state.borrow_mut().fail_on = Some(READ_ID);
        assert_eq!(flash.probe(), Err(HalError::Timeout));
        assert_eq!(flash.jedec_id(), None);
        assert_eq!(state.borrow().write_enables, writes);
    }

    #[test]
    fn program_splits_pages_and_erase_uses_aligned_sector() {
        let (mut flash, state) = device();
        flash.probe().unwrap();
        flash.enable_files();
        let start = FILE_B - 6;
        let data = [0x5a; 280];
        flash.write(start, &data).unwrap();
        assert_eq!(
            state.borrow().programs,
            [(start, 6), (FILE_B, 256), (FILE_B + 256, 18)]
        );
        let mut actual = [0; 280];
        flash.read(start, &mut actual).unwrap();
        assert_eq!(actual, data);
        flash.erase_sector(FILE_B).unwrap();
        assert_eq!(state.borrow().erases, [FILE_B]);
        flash.read(start, &mut actual).unwrap();
        assert_eq!(actual[..6], data[..6]);
        assert!(actual[6..].iter().all(|&byte| byte == 0xff));
        assert!(state.borrow().cs_high);
    }

    #[test]
    fn invalid_access_never_issues_write_enable() {
        let (mut flash, state) = device();
        flash.probe().unwrap();
        flash.enable_files();
        assert_eq!(
            flash.read(CAPACITY, &mut [0]),
            Err(HalError::InvalidChannel)
        );
        assert_eq!(
            flash.read(u32::MAX, &mut [0; 2]),
            Err(HalError::InvalidChannel)
        );
        assert_eq!(flash.read(CAPACITY, &mut []), Ok(()));
        assert_eq!(
            flash.write(CAPACITY - 1, &[0, 0]),
            Err(HalError::InvalidChannel)
        );
        assert_eq!(flash.write(FILE_A - 1, &[0, 0]), Err(HalError::Unsupported));
        assert_eq!(flash.erase_sector(CAPACITY), Err(HalError::InvalidChannel));
        assert_eq!(
            flash.erase_sector(FILE_A + 1),
            Err(HalError::InvalidChannel)
        );
        assert_eq!(
            flash.erase_sector(FILE_A - SECTOR_BYTES),
            Err(HalError::Unsupported)
        );
        assert_eq!(state.borrow().write_enables, 0);

        // A later page requires a 0-to-1 transition, so no earlier page
        // in the same request is programmed.
        state.borrow_mut().memory[PAGE_BYTES as usize] = 0;
        assert_eq!(
            flash.write(FILE_A, &[0x5a; 300]),
            Err(HalError::ProtocolError)
        );
        assert_eq!(state.borrow().write_enables, 0);
        assert_eq!(state.borrow().memory[0], 0xff);
    }

    #[test]
    fn rejected_wel_and_protected_media_are_reported() {
        let (mut flash, state) = device();
        flash.probe().unwrap();
        flash.enable_files();
        state.borrow_mut().ignore_wren = true;
        assert_eq!(flash.write(FILE_A, &[0]), Err(HalError::ProtocolError));
        assert!(state.borrow().programs.is_empty());
        {
            let mut chip = state.borrow_mut();
            chip.ignore_wren = false;
            chip.protect_media = true;
        }
        assert_eq!(flash.write(FILE_A, &[0]), Err(HalError::ProtocolError));
        state.borrow_mut().memory[0] = 0;
        assert_eq!(flash.erase_sector(FILE_A), Err(HalError::ProtocolError));
        state.borrow_mut().retain_wel_when_protected = true;
        assert_eq!(flash.write(FILE_B, &[0]), Err(HalError::ProtocolError));
        assert!(!state.borrow().wel);
        assert!(state.borrow().cs_high);
    }

    #[test]
    fn timeout_and_spi_failure_leave_chip_select_high() {
        let (mut flash, state) = device();
        flash.probe().unwrap();
        flash.enable_files();
        state.borrow_mut().fail_on = Some(READ);
        assert_eq!(flash.read(FILE_A, &mut [0]), Err(HalError::Timeout));
        assert!(state.borrow().cs_high);
        state.borrow_mut().fail_on = Some(PAGE_PROGRAM);
        assert_eq!(flash.write(FILE_A, &[0]), Err(HalError::Timeout));
        assert!(state.borrow().cs_high);
        assert!(!state.borrow().wel);
        {
            let mut chip = state.borrow_mut();
            chip.fail_on = None;
            chip.busy_after_mutation = READY_POLLS + 2;
        }
        assert_eq!(flash.erase_sector(FILE_B), Err(HalError::Timeout));
        assert!(state.borrow().cs_high);
        assert_eq!(state.borrow().busy_reads, 2);
    }
}
