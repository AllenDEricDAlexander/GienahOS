//! Small, low-rate diagnostic log. Fixed slots avoid a mutable index sector.
//! Scan on access so a reboot never needs metadata repair or an implicit erase.
use super::{storage, Error, FlashStorage};
use gienah_bootloader::image::Crc32;
use gienah_hal::HalError;

const SIZE: usize = 128;
const MAGIC: &[u8; 4] = b"GJL1";
const COMMIT: u8 = 0xa5;
const CRC: usize = SIZE - 5;
pub const MAX_TEXT: usize = CRC - 9;
type Block = [u8; SIZE];

fn checksum(b: &Block) -> [u8; 4] {
    let mut crc = Crc32::new();
    crc.update(&b[..CRC]);
    crc.finish().to_le_bytes()
}

fn decode(b: &Block) -> Result<Option<(u32, &str)>, Error> {
    if &b[..4] != MAGIC {
        // A failed initial write can leave just a partial tag. Require an
        // exact byte prefix and erased suffix, never arbitrary foreign data.
        if (0..4).any(|n| b[..n] == MAGIC[..n] && b[n..].iter().all(|&x| x == 0xff)) {
            return Ok(None);
        }
        return Err(Error::Corrupt);
    }
    let n = usize::from(b[8]);
    if b[SIZE - 1] != COMMIT || n > MAX_TEXT || b[CRC..SIZE - 1] != checksum(b) {
        return Ok(None);
    }
    let text = core::str::from_utf8(&b[9..9 + n]).map_err(|_| Error::Corrupt)?;
    Ok(Some((
        u32::from_le_bytes(b[4..8].try_into().unwrap()),
        text,
    )))
}

struct Journal<'a> {
    media: &'a mut dyn FlashStorage,
    start: u32,
    slots: u32,
    per_sector: u32,
    latest: Option<(u32, u32)>,
}

impl<'a> Journal<'a> {
    fn scan(media: &'a mut dyn FlashStorage) -> Result<Self, Error> {
        let layout = storage::Layout::inspect(media).map_err(|_| Error::Media)?;
        let region = layout.log.ok_or(Error::NotMounted)?;
        if layout.sector % SIZE as u32 != 0 || region.len / layout.sector < 2 {
            return Err(Error::Media);
        }
        let mut log = Self {
            media,
            start: region.start,
            slots: region.len / SIZE as u32,
            per_sector: layout.sector / SIZE as u32,
            latest: None,
        };
        let mut b = [0; SIZE];
        for slot in 0..log.slots {
            log.read(slot, &mut b)?;
            if let Some((seq, _)) = decode(&b)? {
                if !log
                    .latest
                    .is_some_and(|(_, old)| seq.wrapping_sub(old) as i32 <= 0)
                {
                    log.latest = Some((slot, seq));
                }
            }
        }
        Ok(log)
    }

    fn addr(&self, slot: u32) -> u32 {
        self.start + slot * SIZE as u32
    }

    fn read(&mut self, slot: u32, b: &mut Block) -> Result<(), Error> {
        self.media
            .read(self.addr(slot), b)
            .map_err(|_| Error::Media)
    }

    fn append(&mut self, text: &str) -> Result<u32, Error> {
        if text.is_empty() || text.len() > MAX_TEXT {
            return Err(Error::OutOfBounds);
        }
        let (mut slot, seq) = self.latest.map_or((0, 1), |(slot, seq)| {
            ((slot + 1) % self.slots, seq.wrapping_add(1))
        });
        let mut b = [0; SIZE];
        loop {
            self.read(slot, &mut b)?;
            if b == [0xff; SIZE] {
                break;
            }
            // Skip torn entries within the current sector. Only recycle a
            // different, previously inspected sector, never the latest one.
            if slot % self.per_sector == 0 {
                self.media
                    .erase_sector(self.addr(slot))
                    .map_err(|_| Error::Media)?;
                break;
            }
            slot = (slot + 1) % self.slots;
        }
        let at = self.addr(slot);
        b.fill(0xff);
        b[..4].copy_from_slice(MAGIC);
        b[4..8].copy_from_slice(&seq.to_le_bytes());
        b[8] = text.len() as u8;
        b[9..9 + text.len()].copy_from_slice(text.as_bytes());
        let crc = checksum(&b);
        b[CRC..SIZE - 1].copy_from_slice(&crc);
        self.media.write(at, MAGIC).map_err(|_| Error::Media)?;
        self.media
            .write(at + 4, &b[4..SIZE - 1])
            .map_err(|_| Error::Media)?;
        let mut check = [0; SIZE];
        self.read(slot, &mut check)?;
        if check != b {
            return Err(Error::Media);
        }
        self.media
            .write(at + SIZE as u32 - 1, &[COMMIT])
            .map_err(|_| Error::Media)?;
        self.read(slot, &mut check)?;
        if decode(&check)? != Some((seq, text)) {
            return Err(Error::Media);
        }
        self.latest = Some((slot, seq));
        Ok(seq)
    }

    fn tail(&mut self, count: u32, mut visit: impl FnMut(u32, &str)) -> Result<u32, Error> {
        let Some((last, _)) = self.latest else {
            return Ok(0);
        };
        let mut seen = 0;
        let mut b = [0; SIZE];
        for i in 0..self.slots {
            if seen == count {
                break;
            }
            self.read((last + self.slots - i) % self.slots, &mut b)?;
            if let Some((seq, text)) = decode(&b)? {
                visit(seq, text);
                seen += 1;
            }
        }
        Ok(seen)
    }
}

fn access<T>(f: impl FnOnce(&mut Journal<'_>) -> Result<T, Error>) -> Result<T, Error> {
    if gienah_kernel::port::in_interrupt() {
        return Err(Error::Busy);
    }
    let _wake = crate::power::stay_awake();
    storage::with_log_flash(|flash| Ok(Journal::scan(flash).and_then(|mut j| f(&mut j)))).map_err(
        |e| {
            if e == HalError::Busy {
                Error::Busy
            } else {
                Error::Media
            }
        },
    )?
}

/// Build a bounded log line before reserving the chip. Oversized records
/// fail as a unit rather than leaving a truncated diagnostic message.
pub fn append_fmt(args: core::fmt::Arguments<'_>) -> Result<u32, Error> {
    struct Line {
        bytes: [u8; MAX_TEXT],
        used: usize,
    }
    impl core::fmt::Write for Line {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            let end = self.used.checked_add(text.len()).ok_or(core::fmt::Error)?;
            let dest = self.bytes.get_mut(self.used..end).ok_or(core::fmt::Error)?;
            dest.copy_from_slice(text.as_bytes());
            self.used = end;
            Ok(())
        }
    }
    let mut line = Line {
        bytes: [0; MAX_TEXT],
        used: 0,
    };
    core::fmt::write(&mut line, args).map_err(|_| Error::OutOfBounds)?;
    append(core::str::from_utf8(&line.bytes[..line.used]).map_err(|_| Error::Corrupt)?)
}

/// Commit one record immediately. No file handles or snapshot slots consumed.
pub fn append(text: &str) -> Result<u32, Error> {
    access(|j| j.append(text))
}

/// Visit the newest records first, while holding exclusive access to the chip.
pub fn tail(count: u32, visit: impl FnMut(u32, &str)) -> Result<u32, Error> {
    access(|j| j.tail(count, visit))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Two 512-byte sectors between sentinels, and two disjoint file sectors.
    #[derive(Clone)]
    struct Nor {
        data: [u8; 3072],
        remaining: Option<usize>,
        erases: usize,
    }
    impl Nor {
        fn new() -> Self {
            let mut data = [0x55; 3072];
            data[512..1536].fill(0xff);
            Self {
                data,
                remaining: None,
                erases: 0,
            }
        }
    }
    impl FlashStorage for Nor {
        fn driver_name(&self) -> &'static str {
            "log-test"
        }
        fn sector_size(&self) -> u32 {
            512
        }
        fn flash_capacity_bytes(&self) -> u32 {
            3072
        }
        fn config_sector_offsets(&self) -> (u32, u32) {
            (0, 0)
        }
        fn ota_region(&self) -> (u32, u32) {
            (0, 0)
        }
        fn file_sectors(&self) -> Option<(u32, u32)> {
            Some((2048, 2560))
        }
        fn log_region(&self) -> Option<(u32, u32)> {
            Some((512, 1024))
        }
        fn read(&mut self, at: u32, dst: &mut [u8]) -> Result<(), HalError> {
            dst.copy_from_slice(&self.data[at as usize..][..dst.len()]);
            Ok(())
        }
        fn erase_sector(&mut self, at: u32) -> Result<(), HalError> {
            assert!(matches!(at, 512 | 1024));
            self.data[at as usize..][..512].fill(0xff);
            self.erases += 1;
            Ok(())
        }
        fn write(&mut self, at: u32, src: &[u8]) -> Result<(), HalError> {
            assert!(at >= 512 && at as usize + src.len() <= 1536);
            for (dst, b) in self.data[at as usize..].iter_mut().zip(src) {
                if let Some(n) = self.remaining.as_mut() {
                    if *n == 0 {
                        return Err(HalError::Timeout);
                    }
                    *n -= 1;
                }
                assert_eq!(*dst & b, *b);
                *dst &= b;
            }
            Ok(())
        }
    }

    #[test]
    fn rotates_by_sector_and_keeps_snapshots_untouched() {
        let mut nor = Nor::new();
        for i in 1..=25 {
            let mut log = Journal::scan(&mut nor).unwrap();
            assert_eq!(log.append("event"), Ok(i));
        }
        let mut log = Journal::scan(&mut nor).unwrap();
        let mut expected = 25;
        assert_eq!(
            log.tail(20, |seq, text| {
                assert_eq!((seq, text), (expected, "event"));
                expected -= 1;
            }),
            Ok(5)
        );
        assert_eq!(nor.erases, 5);
        assert!(nor.data[..512]
            .iter()
            .chain(&nor.data[1536..])
            .all(|&x| x == 0x55));
    }

    #[test]
    fn every_torn_program_keeps_latest_event_and_allows_retry() {
        for previous in [0, 1, 8] {
            let mut good = Nor::new();
            for _ in 0..previous {
                Journal::scan(&mut good).unwrap().append("old").unwrap();
            }
            for cut in 0..SIZE {
                let mut nor = good.clone();
                nor.remaining = Some(cut);
                assert_eq!(
                    Journal::scan(&mut nor).unwrap().append("torn"),
                    Err(Error::Media)
                );
                nor.remaining = None;
                let mut log = Journal::scan(&mut nor).unwrap();
                assert_eq!(
                    log.tail(1, |seq, text| assert_eq!((seq, text), (previous, "old"))),
                    Ok(previous.min(1))
                );
                assert_eq!(log.append("next"), Ok(previous + 1));
                let mut reopened = Journal::scan(&mut nor).unwrap();
                assert_eq!(
                    reopened.tail(1, |seq, text| assert_eq!(
                        (seq, text),
                        (previous + 1, "next")
                    )),
                    Ok(1)
                );
            }
        }
    }

    #[test]
    fn foreign_bytes_stop_writes_and_crc_failure_skips_only_one_entry() {
        let mut nor = Nor::new();
        let mut log = Journal::scan(&mut nor).unwrap();
        assert_eq!(log.append(""), Err(Error::OutOfBounds));
        log.append("first").unwrap();
        log.append("second").unwrap();
        nor.data[512 + SIZE + 9] ^= 1;
        let mut log = Journal::scan(&mut nor).unwrap();
        assert_eq!(
            log.tail(8, |seq, text| assert_eq!((seq, text), (1, "first"))),
            Ok(1)
        );
        nor.data[1535] = 0;
        let before = nor.data;
        assert!(matches!(Journal::scan(&mut nor), Err(Error::Corrupt)));
        assert_eq!(nor.data, before);
    }
}
