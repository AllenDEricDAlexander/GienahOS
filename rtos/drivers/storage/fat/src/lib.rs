#![no_std]
//! Bounded FAT16/FAT32 access to the first MBR partition of a block device.
//! The backend owns media detection and transfer timeouts. This filesystem
//! wrapper never formats a card and only writes inside the checked partition.

use core::cell::Cell;

pub use embedded_sdmmc::{
    Block, BlockCount, BlockDevice, BlockIdx, DirEntry, ShortFileName, TimeSource, Timestamp,
};
use embedded_sdmmc::{Mode, VolumeIdx, VolumeManager};

#[derive(Debug, Clone)]
pub enum Error<E: core::fmt::Debug> {
    Device(E),
    Fat(embedded_sdmmc::Error<AccessError<E>>),
    InvalidPartition,
    InvalidBpb,
    InvalidName,
    Offset { actual: u32 },
    FileTooLarge,
    IncompleteWrite { actual: u32 },
}

#[derive(Debug, Clone)]
pub enum AccessError<E: core::fmt::Debug> {
    Device(E),
    OutOfPartition,
    MediaFailed,
}

impl<E: core::fmt::Debug> From<embedded_sdmmc::Error<AccessError<E>>> for Error<E> {
    fn from(error: embedded_sdmmc::Error<AccessError<E>>) -> Self {
        Self::Fat(error)
    }
}

struct Partition<D> {
    device: D,
    first: u32,
    blocks: u32,
    failed: Cell<bool>,
}

fn le16(block: &Block, offset: usize) -> u16 {
    u16::from_le_bytes([block[offset], block[offset + 1]])
}

fn le32(block: &Block, offset: usize) -> u32 {
    u32::from_le_bytes([
        block[offset],
        block[offset + 1],
        block[offset + 2],
        block[offset + 3],
    ])
}

impl<D: BlockDevice> Partition<D> {
    fn validate(device: D) -> Result<Self, Error<D::Error>> {
        let capacity = device.num_blocks().map_err(Error::Device)?.0;
        let mut sector = [Block::new()];
        device
            .read(&mut sector, BlockIdx(0))
            .map_err(Error::Device)?;
        let mbr = &sector[0];
        let first = le32(mbr, 454);
        let partition_blocks = le32(mbr, 458);
        if le16(mbr, 510) != 0xaa55
            || !matches!(mbr[446], 0 | 0x80)
            || !matches!(mbr[450], 0x04 | 0x06 | 0x0e | 0x0b | 0x0c)
            || first == 0
            || partition_blocks == 0
            || first
                .checked_add(partition_blocks)
                .map_or(true, |end| end > capacity)
        {
            return Err(Error::InvalidPartition);
        }
        device
            .read(&mut sector, BlockIdx(first))
            .map_err(Error::Device)?;
        let blocks = validate_bpb(&sector[0], partition_blocks).ok_or(Error::InvalidBpb)?;
        Ok(Self {
            device,
            first,
            blocks,
            failed: Cell::new(false),
        })
    }

    fn contains(&self, start: BlockIdx, len: usize) -> bool {
        u32::try_from(len).ok().is_some_and(|len| {
            start.0 >= self.first
                && start
                    .0
                    .checked_add(len)
                    .is_some_and(|end| end <= self.first + self.blocks)
        })
    }
}

/// Check geometry before the FAT library performs its own BPB arithmetic.
/// Reject unsupported FAT12/exFAT, invalid sizes and unmirrored FAT32 volumes.
fn validate_bpb(boot: &Block, partition_blocks: u32) -> Option<u32> {
    if le16(boot, 510) != 0xaa55 || le16(boot, 11) != 512 {
        return None;
    }
    let cluster = u32::from(boot[13]);
    let reserved = u32::from(le16(boot, 14));
    let fats = u32::from(boot[16]);
    let roots = u32::from(le16(boot, 17));
    let total16 = u32::from(le16(boot, 19));
    let total = if total16 != 0 {
        total16
    } else {
        le32(boot, 32)
    };
    let fat16 = u32::from(le16(boot, 22));
    let fat = if fat16 != 0 { fat16 } else { le32(boot, 36) };
    if !cluster.is_power_of_two()
        || cluster > 128
        || reserved == 0
        || !matches!(fats, 1 | 2)
        || total == 0
        || total > partition_blocks
        || fat == 0
    {
        return None;
    }
    let root_blocks = roots.div_ceil(16);
    let non_data = reserved
        .checked_add(fats.checked_mul(fat)?)?
        .checked_add(root_blocks)?;
    let clusters = total.checked_sub(non_data)? / cluster;
    if (4085..65525).contains(&clusters) {
        if fat16 == 0 || roots == 0 || u64::from(fat) * 256 < u64::from(clusters) + 2 {
            return None;
        }
    } else if (65525..0x0fff_fff5).contains(&clusters) {
        let root = le32(boot, 44);
        let info = u32::from(le16(boot, 48));
        if fat16 != 0
            || roots != 0
            || total16 != 0
            || le16(boot, 40) & 0x80 != 0
            || le16(boot, 42) != 0
            || root < 2
            || root >= clusters + 2
            || info == 0
            || info >= reserved
            || u64::from(fat) * 128 < u64::from(clusters) + 2
        {
            return None;
        }
    } else {
        return None;
    }
    Some(total)
}

impl<D: BlockDevice> BlockDevice for Partition<D> {
    type Error = AccessError<D::Error>;

    fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
        self.device.num_blocks().map_err(AccessError::Device)
    }

    fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), Self::Error> {
        if self.failed.get() {
            return Err(AccessError::MediaFailed);
        }
        if !(start.0 == 0 && blocks.len() == 1) && !self.contains(start, blocks.len()) {
            self.failed.set(true);
            return Err(AccessError::OutOfPartition);
        }
        self.device.read(blocks, start).map_err(|error| {
            self.failed.set(true);
            AccessError::Device(error)
        })
    }

    fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), Self::Error> {
        if self.failed.get() {
            return Err(AccessError::MediaFailed);
        }
        if !self.contains(start, blocks.len()) {
            self.failed.set(true);
            return Err(AccessError::OutOfPartition);
        }
        // A failed directory lookup inside the FAT implementation may be
        // interpreted as "file not found". Once I/O fails, prohibit all
        // further access in this session so that cannot lead to creation
        // or a metadata update on unreliable/removed media.
        self.device.write(blocks, start).map_err(|error| {
            self.failed.set(true);
            AccessError::Device(error)
        })
    }
}

/// Root-directory 8.3 file access with one volume, directory and file handle.
/// Create a fresh instance per card session to avoid stale media/cache state.
pub struct FatRoot<D: BlockDevice, T: TimeSource> {
    volumes: VolumeManager<Partition<D>, T, 1, 1, 1>,
}

impl<D: BlockDevice, T: TimeSource> FatRoot<D, T> {
    pub fn new(device: D, time: T) -> Result<Self, Error<D::Error>> {
        let partition = Partition::validate(device)?;
        Ok(Self {
            volumes: VolumeManager::new_with_limits(partition, time, 1),
        })
    }

    pub fn check(&self) -> Result<(), Error<D::Error>> {
        let volume = self.volumes.open_volume(VolumeIdx(0))?;
        let root = volume.open_root_dir()?;
        root.close()?;
        volume.close()?;
        Ok(())
    }

    pub fn list(&self, visit: impl FnMut(&DirEntry)) -> Result<(), Error<D::Error>> {
        let volume = self.volumes.open_volume(VolumeIdx(0))?;
        let root = volume.open_root_dir()?;
        root.iterate_dir(visit)?;
        root.close()?;
        volume.close()?;
        Ok(())
    }

    pub fn stat(&self, name: &str) -> Result<DirEntry, Error<D::Error>> {
        let name = Self::filename(name)?;
        let volume = self.volumes.open_volume(VolumeIdx(0))?;
        let root = volume.open_root_dir()?;
        let entry = root.find_directory_entry(name)?;
        root.close()?;
        volume.close()?;
        Ok(entry)
    }

    pub fn read_at(
        &self,
        name: &str,
        offset: u32,
        buffer: &mut [u8],
    ) -> Result<usize, Error<D::Error>> {
        let name = Self::filename(name)?;
        let volume = self.volumes.open_volume(VolumeIdx(0))?;
        let root = volume.open_root_dir()?;
        let file = root.open_file_in_dir(name, Mode::ReadOnly)?;
        file.seek_from_start(offset)?;
        let bytes = file.read(buffer)?;
        file.close()?;
        root.close()?;
        volume.close()?;
        Ok(bytes)
    }

    /// Create a new file exclusively. An existing file is never truncated.
    pub fn create(&self, name: &str) -> Result<(), Error<D::Error>> {
        let name = Self::filename(name)?;
        let volume = self.volumes.open_volume(VolumeIdx(0))?;
        let root = volume.open_root_dir()?;
        match root.find_directory_entry(&name) {
            Ok(_) => return Err(embedded_sdmmc::Error::FileAlreadyExists.into()),
            Err(embedded_sdmmc::Error::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
        let file = root.open_file_in_dir(name, Mode::ReadWriteCreate)?;
        file.close()?;
        root.close()?;
        volume.close()?;
        Ok(())
    }

    /// Append binary data at a known file length. The expected offset
    /// prevents duplicated image chunks if a serial client retries a command.
    pub fn append_at(&self, name: &str, offset: u32, bytes: &[u8]) -> Result<u32, Error<D::Error>> {
        self.append(name, Some(offset), bytes)
    }

    /// Create or append a log record when the caller has no expected offset.
    pub fn append_log(&self, name: &str, bytes: &[u8]) -> Result<u32, Error<D::Error>> {
        self.append(name, None, bytes)
    }

    fn append(
        &self,
        name: &str,
        offset: Option<u32>,
        bytes: &[u8],
    ) -> Result<u32, Error<D::Error>> {
        let name = Self::filename(name)?;
        let volume = self.volumes.open_volume(VolumeIdx(0))?;
        let root = volume.open_root_dir()?;
        let mode = if offset.is_some() {
            Mode::ReadWriteAppend
        } else {
            match root.find_directory_entry(&name) {
                Ok(_) => Mode::ReadWriteAppend,
                Err(embedded_sdmmc::Error::NotFound) => Mode::ReadWriteCreate,
                Err(error) => return Err(error.into()),
            }
        };
        let file = root.open_file_in_dir(name, mode)?;
        let length = file.length();
        if offset.is_some_and(|expected| expected != length) {
            return Err(Error::Offset { actual: length });
        }
        let expected = length
            .checked_add(u32::try_from(bytes.len()).map_err(|_| Error::FileTooLarge)?)
            .ok_or(Error::FileTooLarge)?;
        file.write(bytes)?;
        let length = file.length();
        file.close()?;
        root.close()?;
        volume.close()?;
        if length != expected {
            return Err(Error::IncompleteWrite { actual: length });
        }
        Ok(length)
    }

    fn filename(name: &str) -> Result<ShortFileName, Error<D::Error>> {
        if name.is_empty()
            || matches!(name, "." | "..")
            || name.ends_with('.')
            || name.bytes().filter(|&byte| byte == b'.').count() > 1
            || !name.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(Error::InvalidName);
        }
        ShortFileName::create_from_str(name).map_err(|_| Error::InvalidName)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    struct Disk {
        sectors: RefCell<BTreeMap<u32, Block>>,
        capacity: u32,
        fail_writes: Cell<bool>,
        fail_reads: Cell<bool>,
        writes: Cell<u32>,
    }

    impl Disk {
        fn new(fat32: bool) -> Self {
            const FIRST: u32 = 8;
            let (total, reserved, fat, roots): (u32, u32, u32, u32) = if fat32 {
                (70_000, 32, 600, 0)
            } else {
                (8192, 1, 32, 32)
            };
            let mut mbr = Block::new();
            mbr[450] = if fat32 { 0x0c } else { 0x06 };
            mbr[454..458].copy_from_slice(&FIRST.to_le_bytes());
            mbr[458..462].copy_from_slice(&total.to_le_bytes());
            mbr[510..].copy_from_slice(&[0x55, 0xaa]);
            let mut boot = Block::new();
            boot[0..3].copy_from_slice(&[0xeb, 0x3c, 0x90]);
            boot[11..13].copy_from_slice(&512u16.to_le_bytes());
            boot[13] = 1;
            boot[14..16].copy_from_slice(&(reserved as u16).to_le_bytes());
            boot[16] = 2;
            boot[17..19].copy_from_slice(&(roots as u16).to_le_bytes());
            boot[21] = 0xf8;
            if fat32 {
                boot[32..36].copy_from_slice(&total.to_le_bytes());
                boot[36..40].copy_from_slice(&fat.to_le_bytes());
                boot[44..48].copy_from_slice(&2u32.to_le_bytes());
                boot[48..50].copy_from_slice(&1u16.to_le_bytes());
            } else {
                boot[19..21].copy_from_slice(&(total as u16).to_le_bytes());
                boot[22..24].copy_from_slice(&(fat as u16).to_le_bytes());
            }
            boot[510..].copy_from_slice(&[0x55, 0xaa]);
            let mut table = Block::new();
            if fat32 {
                table[..12].copy_from_slice(&[
                    0xf8, 0xff, 0xff, 0x0f, 0xff, 0xff, 0xff, 0x0f, 0xff, 0xff, 0xff, 0x0f,
                ]);
            } else {
                table[..4].copy_from_slice(&[0xf8, 0xff, 0xff, 0xff]);
            }
            let mut sectors = BTreeMap::new();
            sectors.insert(0, mbr);
            sectors.insert(FIRST, boot);
            sectors.insert(FIRST + reserved, table.clone());
            sectors.insert(FIRST + reserved + fat, table);
            if fat32 {
                let mut info = Block::new();
                info[..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
                info[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
                info[488..492].copy_from_slice(&u32::MAX.to_le_bytes());
                info[492..496].copy_from_slice(&3u32.to_le_bytes());
                info[508..].copy_from_slice(&0xaa55_0000u32.to_le_bytes());
                sectors.insert(FIRST + 1, info);
            }
            Self {
                sectors: RefCell::new(sectors),
                capacity: FIRST + total + 8,
                fail_writes: Cell::new(false),
                fail_reads: Cell::new(false),
                writes: Cell::new(0),
            }
        }
    }

    impl BlockDevice for &Disk {
        type Error = ();
        fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
            Ok(BlockCount(self.capacity))
        }
        fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), Self::Error> {
            if self.fail_reads.get() {
                return Err(());
            }
            let sectors = self.sectors.borrow();
            for (i, block) in blocks.iter_mut().enumerate() {
                let index = start.0 + i as u32;
                if index >= self.capacity {
                    return Err(());
                }
                *block = sectors.get(&index).cloned().unwrap_or_default();
            }
            Ok(())
        }
        fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), Self::Error> {
            self.writes.set(self.writes.get() + 1);
            if self.fail_writes.get() {
                return Err(());
            }
            let mut sectors = self.sectors.borrow_mut();
            for (i, block) in blocks.iter().enumerate() {
                let index = start.0 + i as u32;
                if index >= self.capacity {
                    return Err(());
                }
                sectors.insert(index, block.clone());
            }
            Ok(())
        }
    }

    struct Time;
    impl TimeSource for Time {
        fn get_timestamp(&self) -> Timestamp {
            Timestamp::from_calendar(2026, 12, 26, 12, 0, 0).unwrap()
        }
    }

    fn exercise(fat32: bool) {
        let disk = Disk::new(fat32);
        let image: [u8; 700] = core::array::from_fn(|i| i as u8);
        {
            let fs = FatRoot::new(&disk, Time).unwrap();
            fs.check().unwrap();
            fs.create("IMAGE.RGB").unwrap();
            assert_eq!(fs.append_at("IMAGE.RGB", 0, &image[..500]).unwrap(), 500);
            assert_eq!(fs.append_at("IMAGE.RGB", 500, &image[500..]).unwrap(), 700);
            assert!(matches!(
                fs.create("IMAGE.RGB"),
                Err(Error::Fat(embedded_sdmmc::Error::FileAlreadyExists))
            ));
            assert!(matches!(
                fs.append_at("IMAGE.RGB", 500, &image[500..]),
                Err(Error::Offset { actual: 700 })
            ));
            assert_eq!(fs.append_log("PANEL.LOG", b"first\n").unwrap(), 6);
        }
        // Simulate reinsertion/reboot by discarding the volume manager and its cache.
        let fs = FatRoot::new(&disk, Time).unwrap();
        assert_eq!(fs.stat("IMAGE.RGB").unwrap().size, 700);
        let mut bytes = [0; 700];
        assert_eq!(fs.read_at("IMAGE.RGB", 0, &mut bytes).unwrap(), 700);
        assert_eq!(image, bytes);
        assert_eq!(fs.read_at("IMAGE.RGB", 500, &mut bytes[..]).unwrap(), 200);
        assert_eq!(&bytes[..200], &image[500..]);
        assert_eq!(fs.read_at("IMAGE.RGB", 700, &mut bytes).unwrap(), 0);
        assert_eq!(fs.append_log("PANEL.LOG", b"second\n").unwrap(), 13);
        assert_eq!(fs.read_at("PANEL.LOG", 0, &mut bytes).unwrap(), 13);
        assert_eq!(&bytes[..13], b"first\nsecond\n");
        let mut count = 0;
        fs.list(|_| count += 1).unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn fat16_image_chunks_and_log_survive_remount() {
        exercise(false);
    }

    #[test]
    fn fat32_image_chunks_and_log_survive_remount() {
        exercise(true);
    }

    #[test]
    fn malformed_geometry_and_partition_escape_are_rejected() {
        let disk = Disk::new(true);
        let partition = Partition::validate(&disk).unwrap();
        let data = [Block::new()];
        assert!(matches!(
            partition.write(&data, BlockIdx(0)),
            Err(AccessError::OutOfPartition)
        ));
        assert!(matches!(
            partition.write(&data, BlockIdx(70_008)),
            Err(AccessError::MediaFailed)
        ));
        let partition = Partition::validate(&disk).unwrap();
        assert!(matches!(
            partition.write(&data, BlockIdx(70_008)),
            Err(AccessError::OutOfPartition)
        ));
        disk.sectors.borrow_mut().get_mut(&8).unwrap()[13] = 0;
        assert!(matches!(FatRoot::new(&disk, Time), Err(Error::InvalidBpb)));
    }

    #[test]
    fn write_error_reaches_caller() {
        let disk = Disk::new(false);
        let fs = FatRoot::new(&disk, Time).unwrap();
        fs.create("SAFE.BIN").unwrap();
        disk.fail_writes.set(true);
        assert!(matches!(
            fs.append_at("SAFE.BIN", 0, &[1, 2, 3]),
            Err(Error::Fat(embedded_sdmmc::Error::DeviceError(_)))
        ));
    }

    #[test]
    fn invalid_names_and_failed_media_never_attempt_create() {
        let disk = Disk::new(false);
        let fs = FatRoot::new(&disk, Time).unwrap();
        for name in ["", ".", "..", "LONG-NAME.TXT", "X.Y.Z", "X.", "../BAD"] {
            assert!(matches!(fs.create(name), Err(Error::InvalidName)));
        }
        let partition = Partition::validate(&disk).unwrap();
        disk.fail_reads.set(true);
        let mut blocks = [Block::new()];
        assert!(matches!(
            partition.read(&mut blocks, BlockIdx(8)),
            Err(AccessError::Device(()))
        ));
        disk.fail_reads.set(false);
        assert!(matches!(
            partition.write(&blocks, BlockIdx(8)),
            Err(AccessError::MediaFailed)
        ));
        assert_eq!(disk.writes.get(), 0);
    }
}
