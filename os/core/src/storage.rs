//! Bounded NOR partitions. Keep configuration, OTA staging and optional
//! snapshots isolated even when the underlying driver accepts raw addresses.

use crate::device;
use gienah_hal::{FlashStorage, HalError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub start: u32,
    pub len: u32,
}

impl Region {
    fn contains(self, start: u32, len: u32) -> bool {
        start
            .checked_sub(self.start)
            .and_then(|within| within.checked_add(len))
            .is_some_and(|end| end <= self.len)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub capacity: u32,
    pub sector: u32,
    pub config: [Region; 2],
    pub ota: Region,
    pub files: Option<[Region; 2]>,
}

impl Layout {
    pub fn inspect(flash: &dyn FlashStorage) -> Result<Self, HalError> {
        let sector = flash.sector_size();
        let capacity = flash.flash_capacity_bytes();
        let pair = |(a, b)| {
            [
                Region {
                    start: a,
                    len: sector,
                },
                Region {
                    start: b,
                    len: sector,
                },
            ]
        };
        let (start, len) = flash.ota_region();
        let map = Self {
            capacity,
            sector,
            config: pair(flash.config_sector_offsets()),
            ota: Region { start, len },
            files: flash.file_sectors().map(pair),
        };
        if sector == 0 || capacity % sector != 0 {
            return Err(HalError::InvalidChannel);
        }
        let areas = || {
            map.config
                .iter()
                .chain(core::iter::once(&map.ota))
                .chain(map.files.iter().flatten())
        };
        for (i, p) in areas().enumerate() {
            let end = p.start.checked_add(p.len).ok_or(HalError::InvalidChannel)?;
            if p.len == 0 || p.start % sector != 0 || p.len % sector != 0 || end > capacity {
                return Err(HalError::InvalidChannel);
            }
            if areas()
                .take(i)
                .any(|other| p.start < other.start + other.len && other.start < end)
            {
                return Err(HalError::InvalidChannel);
            }
        }
        Ok(map)
    }
}

#[derive(Clone, Copy)]
enum Area {
    Config,
    Ota,
    #[cfg(feature = "fs")]
    Files,
}

struct ScopedFlash<'a> {
    raw: &'a mut dyn FlashStorage,
    map: Layout,
    area: Area,
}

impl ScopedFlash<'_> {
    fn check(&self, at: u32, len: usize) -> Result<(), HalError> {
        let len = u32::try_from(len).map_err(|_| HalError::InvalidChannel)?;
        let valid = match self.area {
            Area::Config => self.map.config.iter().any(|p| p.contains(at, len)),
            Area::Ota => self.map.ota.contains(at, len),
            #[cfg(feature = "fs")]
            Area::Files => self.map.files.iter().flatten().any(|p| p.contains(at, len)),
        };
        if valid {
            Ok(())
        } else {
            Err(HalError::InvalidChannel)
        }
    }
}

impl FlashStorage for ScopedFlash<'_> {
    fn driver_name(&self) -> &'static str {
        self.raw.driver_name()
    }
    fn sector_size(&self) -> u32 {
        self.map.sector
    }
    fn flash_capacity_bytes(&self) -> u32 {
        self.map.capacity
    }
    fn config_sector_offsets(&self) -> (u32, u32) {
        (self.map.config[0].start, self.map.config[1].start)
    }
    fn ota_region(&self) -> (u32, u32) {
        (self.map.ota.start, self.map.ota.len)
    }
    fn file_sectors(&self) -> Option<(u32, u32)> {
        self.map.files.map(|r| (r[0].start, r[1].start))
    }
    fn erase_sector(&mut self, at: u32) -> Result<(), HalError> {
        if at % self.map.sector != 0 {
            return Err(HalError::InvalidChannel);
        }
        self.check(at, self.map.sector as usize)?;
        self.raw.erase_sector(at)
    }
    fn read(&mut self, at: u32, bytes: &mut [u8]) -> Result<(), HalError> {
        self.check(at, bytes.len())?;
        self.raw.read(at, bytes)
    }
    fn write(&mut self, at: u32, bytes: &[u8]) -> Result<(), HalError> {
        self.check(at, bytes.len())?;
        self.raw.write(at, bytes)
    }
}

pub fn layout() -> Result<Layout, HalError> {
    device::with_flash(|flash| Layout::inspect(flash))
}

fn access<T>(
    area: Area,
    f: impl FnOnce(&mut dyn FlashStorage) -> Result<T, HalError>,
) -> Result<T, HalError> {
    device::with_flash(|raw| {
        let map = Layout::inspect(raw)?;
        f(&mut ScopedFlash { raw, map, area })
    })
}

pub fn with_config_flash<T>(
    f: impl FnOnce(&mut dyn FlashStorage) -> Result<T, HalError>,
) -> Result<T, HalError> {
    access(Area::Config, f)
}

pub fn with_ota_flash<T>(
    f: impl FnOnce(&mut dyn FlashStorage) -> Result<T, HalError>,
) -> Result<T, HalError> {
    access(Area::Ota, f)
}

#[cfg(feature = "fs")]
pub fn with_file_flash<T>(
    f: impl FnOnce(&mut dyn FlashStorage) -> Result<T, HalError>,
) -> Result<T, HalError> {
    access(Area::Files, f)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Flash {
        ota: (u32, u32),
        touched: usize,
    }

    impl FlashStorage for Flash {
        fn driver_name(&self) -> &'static str {
            "test"
        }
        fn flash_capacity_bytes(&self) -> u32 {
            0x8000
        }
        fn config_sector_offsets(&self) -> (u32, u32) {
            (0x1000, 0x2000)
        }
        fn ota_region(&self) -> (u32, u32) {
            self.ota
        }
        fn file_sectors(&self) -> Option<(u32, u32)> {
            Some((0x6000, 0x7000))
        }
        fn read(&mut self, _: u32, _: &mut [u8]) -> Result<(), HalError> {
            panic!()
        }
        fn erase_sector(&mut self, _: u32) -> Result<(), HalError> {
            self.touched += 1;
            Ok(())
        }
        fn write(&mut self, _: u32, _: &[u8]) -> Result<(), HalError> {
            self.touched += 1;
            Ok(())
        }
    }

    #[test]
    fn layout_rejects_overlap_unaligned_and_wrapped_offsets() {
        for ota in [
            (0x2000, 0x1000),
            (0x3001, 0x1000),
            (0x3000, 0x4000),
            (0x3000, 0),
            (0xffff_f000, 0x1000),
            (0x8000, 0x1000),
        ] {
            assert!(Layout::inspect(&Flash { ota, touched: 0 }).is_err());
        }
    }

    #[test]
    fn partitions_do_not_cross_or_reach_boot_and_reserved_sectors() {
        let mut flash = Flash {
            ota: (0x3000, 0x3000),
            touched: 0,
        };
        let map = Layout::inspect(&flash).unwrap();
        let mut scoped = ScopedFlash {
            raw: &mut flash,
            map,
            area: Area::Config,
        };
        assert!(scoped.write(0x1fff, &[1, 2]).is_err());
        assert!(scoped.read(u32::MAX, &mut [0]).is_err());
        assert!(scoped.erase_sector(0).is_err());
        assert!(scoped.erase_sector(0x1010).is_err());
        assert!(scoped.write(0x3000, &[1]).is_err());
        scoped.erase_sector(0x1000).unwrap();
        scoped.area = Area::Ota;
        assert!(scoped.write(0x2000, &[1]).is_err());
        assert!(scoped.write(0x5fff, &[1, 2]).is_err());
        scoped.write(0x5fff, &[1]).unwrap();
        assert_eq!(flash.touched, 2);
    }
}
