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
        self.len != 0
            && start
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
    pub log: Option<Region>,
}

impl Layout {
    /// An external data chip need not hold firmware or provisioning records.
    pub fn data_only(&self) -> bool {
        self.ota.len == 0
    }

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
        let offsets = flash.config_sector_offsets();
        let data_only = offsets == (0, 0) && (start, len) == (0, 0);
        let map = Self {
            capacity,
            sector,
            config: if data_only {
                [Region { start: 0, len: 0 }; 2]
            } else {
                pair(offsets)
            },
            ota: Region { start, len },
            files: flash.file_sectors().map(pair),
            log: flash.log_region().map(|(start, len)| Region { start, len }),
        };
        if capacity == 0 || sector == 0 || capacity % sector != 0 {
            return Err(HalError::InvalidChannel);
        }
        let areas = || {
            map.config
                .iter()
                .chain(core::iter::once(&map.ota))
                .filter(|_| !data_only)
                .chain(map.files.iter().flatten())
                .chain(map.log.iter())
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
    #[cfg(feature = "fs")]
    Log,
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
            Area::Log => self.map.log.is_some_and(|p| p.contains(at, len)),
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
    fn log_region(&self) -> Option<(u32, u32)> {
        self.map.log.map(|r| (r.start, r.len))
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
        if map.data_only() && matches!(area, Area::Config | Area::Ota) {
            return Err(HalError::Unsupported);
        }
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

#[cfg(feature = "fs")]
pub(crate) fn with_log_flash<T>(
    f: impl FnOnce(&mut dyn FlashStorage) -> Result<T, HalError>,
) -> Result<T, HalError> {
    access(Area::Log, f)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Flash {
        config: (u32, u32),
        ota: (u32, u32),
        touched: usize,
        log: Option<(u32, u32)>,
    }

    impl FlashStorage for Flash {
        fn driver_name(&self) -> &'static str {
            "test"
        }
        fn flash_capacity_bytes(&self) -> u32 {
            0x8000
        }
        fn config_sector_offsets(&self) -> (u32, u32) {
            self.config
        }
        fn ota_region(&self) -> (u32, u32) {
            self.ota
        }
        fn file_sectors(&self) -> Option<(u32, u32)> {
            Some((0x6000, 0x7000))
        }
        fn log_region(&self) -> Option<(u32, u32)> {
            self.log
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

    #[cfg(feature = "fs")]
    #[test]
    fn journal_is_disjoint_and_restricted_to_assigned_sectors() {
        let mut flash = Flash {
            config: (0x1000, 0x2000),
            ota: (0x3000, 0x1000),
            log: None,
            touched: 0,
        };
        for bad in [
            (0x1000, 0x1000),
            (0x3000, 0x1000),
            (0x4001, 0x1000),
            (0x5000, 0x2000),
            (0x8000, 0x1000),
            (0xffff_f000, 0x2000),
        ] {
            flash.log = Some(bad);
            assert!(Layout::inspect(&flash).is_err());
        }
        flash.log = Some((0x4000, 0x2000));
        let map = Layout::inspect(&flash).unwrap();
        let mut scoped = ScopedFlash {
            raw: &mut flash,
            map,
            area: Area::Log,
        };
        assert!(scoped.write(0x3fff, &[1, 2]).is_err());
        assert!(scoped.write(0x5fff, &[1, 2]).is_err());
        assert!(scoped.erase_sector(0x6000).is_err());
        scoped.erase_sector(0x4000).unwrap();
        scoped.write(0x5fff, &[1]).unwrap();
        scoped.area = Area::Files;
        assert!(scoped.erase_sector(0x5000).is_err());
        assert_eq!(flash.touched, 2);
    }

    #[test]
    fn data_only_nor_exposes_no_config_or_ota_bytes() {
        let mut flash = Flash {
            config: (0, 0),
            ota: (0, 0),
            log: None,
            touched: 0,
        };
        let map = Layout::inspect(&flash).unwrap();
        assert!(map.data_only());
        for area in [Area::Config, Area::Ota] {
            let mut scoped = ScopedFlash {
                raw: &mut flash,
                map,
                area,
            };
            assert!(scoped.erase_sector(0).is_err());
            assert!(scoped.write(0, &[]).is_err());
            assert!(scoped.write(0x6000, &[1]).is_err());
        }
        assert_eq!(flash.touched, 0);
        #[cfg(feature = "fs")]
        {
            let mut files = ScopedFlash {
                raw: &mut flash,
                map,
                area: Area::Files,
            };
            assert!(files.write(0x5fff, &[0, 1]).is_err());
            files.erase_sector(0x6000).unwrap();
            files.write(0x7fff, &[2]).unwrap();
            assert_eq!(flash.touched, 2);
        }
        flash.ota = (0x3000, 0x3000);
        assert!(Layout::inspect(&flash).is_err());
        flash.config = (0x1000, 0x2000);
        flash.ota = (0, 0);
        assert!(Layout::inspect(&flash).is_err());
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
            assert!(Layout::inspect(&Flash {
                config: (0x1000, 0x2000),
                ota,
                log: None,
                touched: 0
            })
            .is_err());
        }
    }

    #[test]
    fn partitions_do_not_cross_or_reach_boot_and_reserved_sectors() {
        let mut flash = Flash {
            config: (0x1000, 0x2000),
            ota: (0x3000, 0x3000),
            log: None,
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
