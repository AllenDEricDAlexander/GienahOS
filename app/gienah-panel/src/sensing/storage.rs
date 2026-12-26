//! Persistent MPU6050 calibration on the panel's 24C02. A versioned,
//! checksummed record occupies each of two 32-byte slots; the commit byte
//! is written only after the complete staging record has been read back.

use gienah_os_core::{
    device::{self, DeviceHandle},
    hal::HalError,
    io::IoOptions,
    kernel::{delay_ms, Timeout},
    resource::Owner,
};

const EEPROM: u8 = 0x50;
const SLOT_BASES: [u8; 2] = [0x80, 0xa0];
const SLOT_BYTES: usize = 32;
const MAGIC: [u8; 4] = *b"MPC1";
const CRC_OFFSET: usize = 26;
const RESERVED_OFFSET: usize = 30;
const COMMIT_OFFSET: usize = 31;
const COMMITTED: u8 = 0xa5;
const ERASED: u8 = 0xff;

type Bytes = [u8; SLOT_BYTES];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Record {
    pub negative: [i16; 3],
    pub positive: [i16; 3],
    pub gyro: [i16; 3],
}

impl Record {
    pub fn valid_pair(negative: i16, positive: i16) -> bool {
        let (lo, hi) = (i32::from(negative), i32::from(positive));
        (-1350..=-650).contains(&lo)
            && (650..=1350).contains(&hi)
            && (1600..=2400).contains(&(hi - lo))
            && (hi + lo).abs() <= 500
    }

    pub fn valid(&self) -> bool {
        (0..3).all(|i| {
            Self::valid_pair(self.negative[i], self.positive[i])
                && i32::from(self.gyro[i]).abs() <= 20_000
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    sequence: u32,
    record: Record,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Blank,
    Incomplete,
    Invalid,
    Foreign,
    Valid(Entry),
}

fn erased(bytes: &[u8]) -> bool {
    bytes.iter().all(|&byte| byte == ERASED)
}

// IEEE CRC-32, covering magic/version, sequence and all calibration values.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn word(bytes: &Bytes, offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn encode(entry: Entry) -> Bytes {
    let mut bytes = [ERASED; SLOT_BYTES];
    bytes[..4].copy_from_slice(&MAGIC);
    bytes[4..8].copy_from_slice(&entry.sequence.to_le_bytes());
    let mut offset = 8;
    for value in entry
        .record
        .negative
        .iter()
        .chain(&entry.record.positive)
        .chain(&entry.record.gyro)
    {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        offset += 2;
    }
    let crc = crc32(&bytes[..CRC_OFFSET]);
    bytes[CRC_OFFSET..RESERVED_OFFSET].copy_from_slice(&crc.to_le_bytes());
    bytes
}

fn inspect(bytes: &Bytes) -> Slot {
    if erased(bytes) {
        return Slot::Blank;
    }
    if bytes[..4] != MAGIC {
        // On first use, ownership is established one magic byte at a time
        // before writing any other data. A matching prefix with an untouched
        // suffix is recoverable. Preserve all other unrecognized content.
        return if (1..MAGIC.len()).any(|len| bytes[..len] == MAGIC[..len] && erased(&bytes[len..]))
        {
            Slot::Incomplete
        } else {
            Slot::Foreign
        };
    }
    if bytes[RESERVED_OFFSET] != ERASED {
        return Slot::Foreign;
    }
    if bytes[COMMIT_OFFSET] != COMMITTED {
        return Slot::Incomplete;
    }
    if word(bytes, CRC_OFFSET) != crc32(&bytes[..CRC_OFFSET]) {
        return Slot::Invalid;
    }
    let mut record = Record {
        negative: [0; 3],
        positive: [0; 3],
        gyro: [0; 3],
    };
    let mut offset = 8;
    for axes in [&mut record.negative, &mut record.positive, &mut record.gyro] {
        for axis in axes {
            *axis = i16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
            offset += 2;
        }
    }
    if record.valid() {
        Slot::Valid(Entry {
            sequence: word(bytes, 4),
            record,
        })
    } else {
        Slot::Invalid
    }
}

trait Media {
    fn read(&mut self, offset: u8, bytes: &mut [u8]) -> Result<(), HalError>;
    fn write_byte(&mut self, offset: u8, value: u8) -> Result<(), HalError>;
}

struct Eeprom(DeviceHandle);

impl Media for Eeprom {
    fn read(&mut self, offset: u8, bytes: &mut [u8]) -> Result<(), HalError> {
        let options = IoOptions::new(Owner::BOARD, Timeout::from_ms(100));
        device::with_i2c_request(self.0, options, |bus| {
            bus.write_read(EEPROM, &[offset], bytes)
        })
    }

    fn write_byte(&mut self, offset: u8, value: u8) -> Result<(), HalError> {
        let options = IoOptions::new(Owner::BOARD, Timeout::from_ms(100));
        device::with_i2c_request(self.0, options, |bus| bus.write(EEPROM, &[offset, value]))?;
        // The board uses 10 ms for the EEPROM's internal write cycle. A
        // byte write avoids dependencies on manufacturer-specific page
        // sizes. The lease is already released, so sensing can continue.
        delay_ms(10);
        Ok(())
    }
}

fn read_slot(media: &mut impl Media, index: usize) -> Result<Bytes, HalError> {
    let mut bytes = [0; SLOT_BYTES];
    media.read(SLOT_BASES[index], &mut bytes)?;
    Ok(bytes)
}

fn slots(media: &mut impl Media) -> Result<[Slot; 2], HalError> {
    Ok([
        inspect(&read_slot(media, 0)?),
        inspect(&read_slot(media, 1)?),
    ])
}

fn latest(slots: [Slot; 2]) -> Option<(usize, Entry)> {
    match slots {
        [Slot::Valid(a), Slot::Valid(b)] => {
            if b.sequence.wrapping_sub(a.sequence) as i32 > 0 {
                Some((1, b))
            } else {
                Some((0, a))
            }
        }
        [Slot::Valid(a), _] => Some((0, a)),
        [_, Slot::Valid(b)] => Some((1, b)),
        _ => None,
    }
}

fn load_from(media: &mut impl Media) -> Result<Option<Record>, HalError> {
    let slots = slots(media)?;
    if let Some((_, entry)) = latest(slots) {
        return Ok(Some(entry.record));
    }
    if slots
        .iter()
        .any(|slot| matches!(slot, Slot::Invalid | Slot::Foreign))
    {
        return Err(HalError::ProtocolError);
    }
    Ok(None)
}

fn write_checked(
    media: &mut impl Media,
    offset: u8,
    before: u8,
    value: u8,
) -> Result<(), HalError> {
    if before == value {
        return Ok(());
    }
    media.write_byte(offset, value)?;
    let mut check = [0];
    media.read(offset, &mut check)?;
    if check[0] == value {
        Ok(())
    } else {
        Err(HalError::ProtocolError)
    }
}

fn save_to(media: &mut impl Media, record: Record) -> Result<(), HalError> {
    if !record.valid() {
        return Err(HalError::InvalidChannel);
    }
    let slots = slots(media)?;
    let (target, sequence) = if let Some((index, entry)) = latest(slots) {
        if entry.record == record {
            return Ok(()); // No extra EEPROM wear for an unchanged record.
        }
        (1 - index, entry.sequence.wrapping_add(1))
    } else {
        // A blank or previously claimed slot can be initialized. Prior
        // firmware or user data at the other slot stays untouched.
        (
            slots
                .iter()
                .position(|slot| !matches!(slot, Slot::Foreign))
                .ok_or(HalError::ProtocolError)?,
            0,
        )
    };
    if slots[target] == Slot::Foreign {
        return Err(HalError::ProtocolError);
    }
    let entry = Entry { sequence, record };
    let mut staged = encode(entry);
    let before = read_slot(media, target)?;
    if inspect(&before) != slots[target] {
        return Err(HalError::ProtocolError);
    }
    let base = SLOT_BASES[target];
    let commit = base + COMMIT_OFFSET as u8;

    // Invalidate the old target's commit byte before touching its contents.
    // Readback detects write protection or an unsuccessful invalidation.
    write_checked(media, commit, before[COMMIT_OFFSET], ERASED)?;
    for (offset, &value) in staged[..COMMIT_OFFSET].iter().enumerate() {
        write_checked(media, base + offset as u8, before[offset], value)?;
    }
    if read_slot(media, target)? != staged {
        return Err(HalError::ProtocolError);
    }
    write_checked(media, commit, ERASED, COMMITTED)?;
    staged[COMMIT_OFFSET] = COMMITTED;
    if read_slot(media, target)? != staged {
        return Err(HalError::ProtocolError);
    }
    Ok(())
}

/// Read either committed slot without writing any EEPROM bytes.
pub(super) fn load(bus: DeviceHandle) -> Result<Option<Record>, HalError> {
    load_from(&mut Eeprom(bus))
}

/// Called by the Shell task. May block this task during EEPROM write
/// cycles, but never holds an I²C lease while waiting.
#[inline(never)]
pub(super) fn save(bus: DeviceHandle, record: Record) -> Result<(), HalError> {
    save_to(&mut Eeprom(bus), record)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: Record = Record {
        negative: [-1000, -990, -800],
        positive: [1000, 1010, 900],
        gyro: [-2310, -426, -1192],
    };
    const SECOND: Record = Record {
        negative: [-1050, -1020, -990],
        positive: [1010, 980, 1060],
        gyro: [10, 100, -50],
    };

    #[derive(Clone)]
    struct Mock {
        bytes: [u8; 256],
        writes: usize,
        fail_after: Option<usize>,
        write_protected: bool,
        offline: bool,
    }

    impl Mock {
        fn new() -> Self {
            Self {
                bytes: [ERASED; 256],
                writes: 0,
                fail_after: None,
                write_protected: false,
                offline: false,
            }
        }

        fn populate(&mut self, index: usize, entry: Entry) {
            let mut bytes = encode(entry);
            bytes[COMMIT_OFFSET] = COMMITTED;
            let offset = usize::from(SLOT_BASES[index]);
            self.bytes[offset..offset + SLOT_BYTES].copy_from_slice(&bytes);
        }
    }

    impl Media for Mock {
        fn read(&mut self, offset: u8, bytes: &mut [u8]) -> Result<(), HalError> {
            if self.offline {
                return Err(HalError::BusNack);
            }
            let start = usize::from(offset);
            bytes.copy_from_slice(&self.bytes[start..start + bytes.len()]);
            Ok(())
        }

        fn write_byte(&mut self, offset: u8, value: u8) -> Result<(), HalError> {
            if self.fail_after == Some(self.writes) {
                return Err(HalError::Timeout);
            }
            let offset = usize::from(offset);
            assert!((0x80..0xc0).contains(&offset));
            self.writes += 1;
            if !self.write_protected {
                self.bytes[offset] = value;
            }
            Ok(())
        }
    }

    #[test]
    fn round_trips_and_rotates_without_writing_unchanged_data() {
        let mut media = Mock::new();
        media.bytes[0] = 14;
        media.bytes[255] = 0x36;
        assert_eq!(load_from(&mut media), Ok(None));
        save_to(&mut media, FIRST).unwrap();
        assert_eq!(load_from(&mut media), Ok(Some(FIRST)));
        let writes = media.writes;
        save_to(&mut media, FIRST).unwrap();
        assert_eq!(media.writes, writes);
        save_to(&mut media, SECOND).unwrap();
        assert_eq!(load_from(&mut media), Ok(Some(SECOND)));
        save_to(&mut media, FIRST).unwrap();
        assert_eq!(load_from(&mut media), Ok(Some(FIRST)));
        assert_eq!(media.bytes[0], 14);
        assert_eq!(media.bytes[255], 0x36);
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn validates_range_and_rejects_unreasonable_committed_values() {
        assert!(FIRST.valid());
        for invalid in [
            Record {
                negative: [-649; 3],
                ..FIRST
            },
            Record {
                positive: [1351; 3],
                ..FIRST
            },
            Record {
                negative: [-650; 3],
                positive: [650; 3],
                ..FIRST
            },
            Record {
                negative: [-1350; 3],
                positive: [1350; 3],
                ..FIRST
            },
            Record {
                negative: [-1350; 3],
                positive: [849; 3],
                ..FIRST
            },
            Record {
                gyro: [0, i16::MIN, 0],
                ..FIRST
            },
        ] {
            assert!(!invalid.valid());
            let mut media = Mock::new();
            assert_eq!(save_to(&mut media, invalid), Err(HalError::InvalidChannel));
            assert_eq!(media.writes, 0);
            media.populate(
                0,
                Entry {
                    sequence: 0,
                    record: invalid,
                },
            );
            assert_eq!(load_from(&mut media), Err(HalError::ProtocolError));
        }
    }

    #[test]
    fn protects_foreign_slots_and_reports_unavailable_devices() {
        let mut media = Mock::new();
        media.bytes[0x90] = 0x36;
        let foreign = media.bytes;
        assert_eq!(load_from(&mut media), Err(HalError::ProtocolError));
        save_to(&mut media, FIRST).unwrap();
        assert_eq!(&media.bytes[0x80..0xa0], &foreign[0x80..0xa0]);
        let before = media.bytes;
        assert_eq!(save_to(&mut media, SECOND), Err(HalError::ProtocolError));
        assert_eq!(media.bytes, before);
        media.offline = true;
        assert_eq!(load_from(&mut media), Err(HalError::BusNack));
        assert_eq!(save_to(&mut media, SECOND), Err(HalError::BusNack));

        let mut media = Mock::new();
        media.bytes[0x80..0x84].copy_from_slice(b"MPC2");
        media.bytes[0xa0] = 0;
        assert_eq!(save_to(&mut media, FIRST), Err(HalError::ProtocolError));
        assert_eq!(media.writes, 0);
    }

    #[test]
    fn corrupted_latest_falls_back_and_sequence_wraps() {
        let mut media = Mock::new();
        media.populate(
            0,
            Entry {
                sequence: u32::MAX,
                record: FIRST,
            },
        );
        save_to(&mut media, SECOND).unwrap();
        assert_eq!(load_from(&mut media), Ok(Some(SECOND)));
        media.bytes[0xa0 + 10] ^= 1;
        assert_eq!(load_from(&mut media), Ok(Some(FIRST)));
        save_to(&mut media, SECOND).unwrap();
        assert_eq!(load_from(&mut media), Ok(Some(SECOND)));
    }

    #[test]
    fn detects_write_protection_before_commit() {
        let mut media = Mock::new();
        save_to(&mut media, FIRST).unwrap();
        save_to(&mut media, SECOND).unwrap();
        let before = media.bytes;
        media.write_protected = true;
        // Both target slots were committed; a protected device may ACK the
        // invalidation byte without programming it.
        assert_eq!(save_to(&mut media, FIRST), Err(HalError::ProtocolError));
        assert_eq!(load_from(&mut media), Ok(Some(SECOND)));
        assert_eq!(media.bytes, before);
    }

    #[test]
    fn survives_interruption_at_every_byte_of_first_save_or_replacement() {
        for existing in [0, 1, 2] {
            let mut original = Mock::new();
            if existing >= 1 {
                save_to(&mut original, FIRST).unwrap();
            }
            if existing >= 2 {
                save_to(&mut original, SECOND).unwrap();
            }
            let previous = load_from(&mut original).unwrap();
            let new = if existing == 2 { FIRST } else { SECOND };
            let mut completed = original.clone();
            save_to(&mut completed, new).unwrap();
            for fail in original.writes..completed.writes {
                let mut torn = original.clone();
                torn.fail_after = Some(fail);
                assert_eq!(save_to(&mut torn, new), Err(HalError::Timeout));
                assert_eq!(load_from(&mut torn), Ok(previous), "cut after {fail} bytes");
                torn.fail_after = None;
                save_to(&mut torn, new).unwrap();
                assert_eq!(load_from(&mut torn), Ok(Some(new)));
            }
        }
    }
}
