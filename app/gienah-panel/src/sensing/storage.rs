//! Persistent panel preferences, MPU6050 and touchscreen calibration on 24C02.
//! Each format owns two disjoint 32-byte slots. The commit byte is written
//! only after the complete versioned, checksummed record has been read back.

use crate::peripherals::preferences::Preferences;
use core::sync::atomic::{AtomicBool, Ordering};
use gienah_os_core::{
    device::{self, DeviceHandle},
    hal::HalError,
    io::IoOptions,
    kernel::{delay_ms, Timeout},
    resource::Owner,
};

const EEPROM: u8 = 0x50;
const SLOT_BYTES: usize = 32;
const CRC_OFFSET: usize = 26;
const RESERVED_OFFSET: usize = 30;
const COMMIT_OFFSET: usize = 31;
const COMMITTED: u8 = 0xa5;
const ERASED: u8 = 0xff;

type Bytes = [u8; SLOT_BYTES];
type Payload = [u8; CRC_OFFSET - 8];
type TouchPoints = [(u16, u16); 4];

#[derive(Clone, Copy)]
enum Format {
    Motion,
    Touch,
    Preferences,
}

impl Format {
    fn bases(self) -> [u8; 2] {
        // 0xC0–0xFF is left intact for pre-existing board data. Keep the
        // three supported record formats entirely within 0x00–0xBF.
        match self {
            Self::Motion => [0x80, 0xa0],
            Self::Touch => [0x40, 0x60],
            Self::Preferences => [0x00, 0x20],
        }
    }

    fn magic(self) -> [u8; 4] {
        match self {
            Self::Motion => *b"MPC1",
            Self::Touch => *b"TPC1",
            Self::Preferences => *b"PCF1",
        }
    }

    fn valid(self, payload: &Payload) -> bool {
        match self {
            Self::Motion => Record::decode(payload).valid(),
            Self::Touch => decode_points(payload)
                .iter()
                .all(|(x, y)| (16..=4080).contains(x) && (16..=4080).contains(y)),
            Self::Preferences => Preferences::decode(payload).is_some(),
        }
    }
}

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

    fn encode(self) -> Payload {
        let mut payload = [ERASED; CRC_OFFSET - 8];
        for (pair, value) in payload.chunks_exact_mut(2).zip(
            self.negative
                .into_iter()
                .chain(self.positive)
                .chain(self.gyro),
        ) {
            pair.copy_from_slice(&value.to_le_bytes());
        }
        payload
    }

    fn decode(payload: &Payload) -> Self {
        let mut record = Self {
            negative: [0; 3],
            positive: [0; 3],
            gyro: [0; 3],
        };
        for (value, pair) in record
            .negative
            .iter_mut()
            .chain(&mut record.positive)
            .chain(&mut record.gyro)
            .zip(payload.chunks_exact(2))
        {
            *value = i16::from_le_bytes([pair[0], pair[1]]);
        }
        record
    }
}

fn encode_points(points: TouchPoints) -> Payload {
    let mut payload = [ERASED; CRC_OFFSET - 8];
    for (pair, (x, y)) in payload.chunks_exact_mut(4).zip(points) {
        pair[..2].copy_from_slice(&x.to_le_bytes());
        pair[2..].copy_from_slice(&y.to_le_bytes());
    }
    payload
}

fn decode_points(payload: &Payload) -> TouchPoints {
    let mut points = [(0, 0); 4];
    for (point, pair) in points.iter_mut().zip(payload.chunks_exact(4)) {
        *point = (
            u16::from_le_bytes([pair[0], pair[1]]),
            u16::from_le_bytes([pair[2], pair[3]]),
        );
    }
    points
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    sequence: u32,
    payload: Payload,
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

// IEEE CRC-32, covering magic/version, sequence and the entire payload.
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

fn encode(format: Format, entry: Entry) -> Bytes {
    let mut bytes = [ERASED; SLOT_BYTES];
    bytes[..4].copy_from_slice(&format.magic());
    bytes[4..8].copy_from_slice(&entry.sequence.to_le_bytes());
    bytes[8..CRC_OFFSET].copy_from_slice(&entry.payload);
    let crc = crc32(&bytes[..CRC_OFFSET]);
    bytes[CRC_OFFSET..RESERVED_OFFSET].copy_from_slice(&crc.to_le_bytes());
    bytes
}

fn inspect(format: Format, bytes: &Bytes) -> Slot {
    if erased(bytes) {
        return Slot::Blank;
    }
    let magic = format.magic();
    if bytes[..4] != magic {
        // Ownership is established one magic byte at a time before any
        // payload is written. Preserve all other unrecognized content.
        return if (1..magic.len()).any(|len| bytes[..len] == magic[..len] && erased(&bytes[len..]))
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
    let mut payload = [ERASED; CRC_OFFSET - 8];
    payload.copy_from_slice(&bytes[8..CRC_OFFSET]);
    if format.valid(&payload) {
        Slot::Valid(Entry {
            sequence: word(bytes, 4),
            payload,
        })
    } else {
        Slot::Invalid
    }
}

trait Media {
    fn read(&mut self, offset: u8, bytes: &mut [u8]) -> Result<(), HalError>;
    fn write_byte(&mut self, offset: u8, value: u8) -> Result<(), HalError>;
    fn wait_ready(&mut self) {}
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
        device::with_i2c_request(self.0, options, |bus| bus.write(EEPROM, &[offset, value]))
    }
    fn wait_ready(&mut self) {
        // The board uses 10 ms for the EEPROM's internal write cycle. A
        // byte write avoids dependencies on manufacturer-specific page
        // sizes. The lease is already released, so sensing can continue.
        delay_ms(10);
    }
}

fn read_slot(media: &mut impl Media, format: Format, index: usize) -> Result<Bytes, HalError> {
    let mut bytes = [0; SLOT_BYTES];
    media.read(format.bases()[index], &mut bytes)?;
    Ok(bytes)
}

fn slots(media: &mut impl Media, format: Format) -> Result<[Slot; 2], HalError> {
    Ok([
        inspect(format, &read_slot(media, format, 0)?),
        inspect(format, &read_slot(media, format, 1)?),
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

fn load_payload(media: &mut impl Media, format: Format) -> Result<Option<Payload>, HalError> {
    let slots = slots(media, format)?;
    if let Some((_, entry)) = latest(slots) {
        return Ok(Some(entry.payload));
    }
    if slots
        .iter()
        .any(|slot| matches!(slot, Slot::Invalid | Slot::Foreign))
    {
        return Err(HalError::ProtocolError);
    }
    Ok(None)
}

// This application has one physical EEPROM. Only one multi-transaction
// writer at a time may run, without holding the I2C bus between writes.
static WRITING: AtomicBool = AtomicBool::new(false);
struct Writer;
impl Writer {
    fn acquire() -> Result<Self, HalError> {
        WRITING
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| Self)
            .map_err(|_| HalError::Busy)
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        WRITING.store(false, Ordering::Release);
    }
}

struct WritePlan {
    format: Format,
    target: usize,
    before: Bytes,
    staged: Bytes,
    next: usize,
    check: Option<(u8, u8)>,
}

impl WritePlan {
    fn prepare(
        media: &mut impl Media,
        format: Format,
        payload: Payload,
    ) -> Result<Option<Self>, HalError> {
        if !format.valid(&payload) {
            return Err(HalError::InvalidChannel);
        }
        let slots = slots(media, format)?;
        let (target, sequence) = if let Some((index, entry)) = latest(slots) {
            if entry.payload == payload {
                return Ok(None); // No extra EEPROM wear for an unchanged record.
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
        let entry = Entry { sequence, payload };
        let staged = encode(format, entry);
        let before = read_slot(media, format, target)?;
        if inspect(format, &before) != slots[target] {
            return Err(HalError::ProtocolError);
        }

        Ok(Some(Self {
            format,
            target,
            before,
            staged,
            next: 0,
            check: None,
        }))
    }

    /// Invocations must be separated by one write cycle. First invalidate
    /// the target, then stage it, read the entire slot, and commit last.
    /// At most one EEPROM byte is programmed per call.
    fn step(&mut self, media: &mut impl Media) -> Result<bool, HalError> {
        if let Some((address, expected)) = self.check.take() {
            let mut value = [0];
            media.read(address, &mut value)?;
            if value[0] != expected {
                return Err(HalError::ProtocolError);
            }
        }
        let base = self.format.bases()[self.target];
        while self.next <= COMMIT_OFFSET {
            let i = self.next;
            self.next += 1;
            let index = if i == 0 { COMMIT_OFFSET } else { i - 1 };
            let value = self.staged[index];
            if self.before[index] != value {
                let address = base + index as u8;
                media.write_byte(address, value)?;
                self.check = Some((address, value));
                return Ok(false);
            }
        }
        if read_slot(media, self.format, self.target)? != self.staged {
            return Err(HalError::ProtocolError);
        }
        if self.staged[COMMIT_OFFSET] == COMMITTED {
            return Ok(true);
        }
        media.write_byte(base + COMMIT_OFFSET as u8, COMMITTED)?;
        self.staged[COMMIT_OFFSET] = COMMITTED;
        Ok(false)
    }
}

fn save_payload(media: &mut impl Media, format: Format, payload: Payload) -> Result<(), HalError> {
    if let Some(mut plan) = WritePlan::prepare(media, format, payload)? {
        while !plan.step(media)? {
            media.wait_ready();
        }
    }
    Ok(())
}

/// Step automatic saves from panel_io; no sleeps on that path.
pub(crate) struct IncrementalSave {
    _writer: Writer,
    plan: WritePlan,
    last_write: Option<u32>,
}
impl IncrementalSave {
    pub(crate) fn start_touch(
        bus: DeviceHandle,
        points: TouchPoints,
    ) -> Result<Option<Self>, HalError> {
        let writer = Writer::acquire()?;
        let plan = WritePlan::prepare(&mut Eeprom(bus), Format::Touch, encode_points(points))?;
        Ok(Self::with_plan(writer, plan))
    }

    pub(crate) fn start_brightness(
        bus: DeviceHandle,
        brightness: u8,
    ) -> Result<Option<Self>, HalError> {
        let writer = Writer::acquire()?;
        let mut media = Eeprom(bus);
        // Merge only the explicitly changed brightness into the last
        // committed record, while excluding other concurrent writers.
        let plan = prepare_brightness(&mut media, brightness)?;
        Ok(Self::with_plan(writer, plan))
    }

    fn with_plan(writer: Writer, plan: Option<WritePlan>) -> Option<Self> {
        plan.map(|plan| Self {
            _writer: writer,
            plan,
            last_write: None,
        })
    }

    pub(crate) fn poll(&mut self, bus: DeviceHandle, now: u32) -> Result<bool, HalError> {
        if self
            .last_write
            .is_some_and(|last| now.wrapping_sub(last) < 10)
        {
            return Ok(false);
        }
        let done = self.plan.step(&mut Eeprom(bus))?;
        self.last_write = Some(gienah_os_core::kernel::tick_count());
        Ok(done)
    }
}

fn load_from(media: &mut impl Media) -> Result<Option<Record>, HalError> {
    Ok(load_payload(media, Format::Motion)?
        .as_ref()
        .map(Record::decode))
}

fn save_to(media: &mut impl Media, record: Record) -> Result<(), HalError> {
    save_payload(media, Format::Motion, record.encode())
}

fn load_touch_from(media: &mut impl Media) -> Result<Option<TouchPoints>, HalError> {
    Ok(load_payload(media, Format::Touch)?
        .as_ref()
        .map(decode_points))
}

fn save_touch_to(media: &mut impl Media, points: TouchPoints) -> Result<(), HalError> {
    save_payload(media, Format::Touch, encode_points(points))
}

fn load_preferences_from(media: &mut impl Media) -> Result<Option<Preferences>, HalError> {
    Ok(load_payload(media, Format::Preferences)?
        .as_ref()
        .and_then(Preferences::decode))
}

fn prepare_brightness(media: &mut impl Media, value: u8) -> Result<Option<WritePlan>, HalError> {
    let saved = load_preferences_from(media)?.unwrap_or(Preferences::DEFAULT);
    WritePlan::prepare(
        media,
        Format::Preferences,
        saved.with_brightness(value).encode(),
    )
}

fn save_preferences_to(media: &mut impl Media, preferences: Preferences) -> Result<(), HalError> {
    save_payload(media, Format::Preferences, preferences.encode())
}

/// Read either committed slot without writing any EEPROM bytes.
pub(super) fn load(bus: DeviceHandle) -> Result<Option<Record>, HalError> {
    load_from(&mut Eeprom(bus))
}

/// Called by the Shell task. May block this task during EEPROM write
/// cycles, but never holds an I²C lease while waiting.
#[inline(never)]
pub(super) fn save(bus: DeviceHandle, record: Record) -> Result<(), HalError> {
    let _writer = Writer::acquire()?;
    save_to(&mut Eeprom(bus), record)
}

/// Read the touchscreen's four raw calibration samples from either committed slot.
pub(crate) fn load_touch(bus: DeviceHandle) -> Result<Option<[(u16, u16); 4]>, HalError> {
    load_touch_from(&mut Eeprom(bus))
}

/// Save a validated touch sample set using the same readback/commit protocol.
#[inline(never)]
pub(crate) fn save_touch(bus: DeviceHandle, points: [(u16, u16); 4]) -> Result<(), HalError> {
    let _writer = Writer::acquire()?;
    save_touch_to(&mut Eeprom(bus), points)
}

/// Read settings without modifying any EEPROM data.
pub(crate) fn load_preferences(bus: DeviceHandle) -> Result<Option<Preferences>, HalError> {
    load_preferences_from(&mut Eeprom(bus))
}

/// Called only by the Shell. Share the same writer as both calibrations.
#[inline(never)]
pub(crate) fn save_preferences(
    bus: DeviceHandle,
    preferences: Preferences,
) -> Result<(), HalError> {
    let _writer = Writer::acquire()?;
    save_preferences_to(&mut Eeprom(bus), preferences)
}

#[cfg(test)]
mod tests {
    extern crate std;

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

        fn populate(&mut self, index: usize, sequence: u32, record: Record) {
            let format = Format::Motion;
            let mut bytes = encode(
                format,
                Entry {
                    sequence,
                    payload: record.encode(),
                },
            );
            bytes[COMMIT_OFFSET] = COMMITTED;
            let offset = usize::from(format.bases()[index]);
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
            assert!(offset < 0xc0);
            self.writes += 1;
            if !self.write_protected {
                self.bytes[offset] = value;
            }
            Ok(())
        }
    }

    #[test]
    fn legacy_motion_bytes_are_unchanged() {
        const MPC1: [u8; SLOT_BYTES] = [
            0x4d, 0x50, 0x43, 0x31, 0x00, 0x00, 0x00, 0x00, 0x18, 0xfc, 0x22, 0xfc, 0xe0, 0xfc,
            0xe8, 0x03, 0xf2, 0x03, 0x84, 0x03, 0xfa, 0xf6, 0x56, 0xfe, 0x58, 0xfb, 0x5b, 0x06,
            0xf9, 0xf0, 0xff, 0xa5,
        ];
        let mut media = Mock::new();
        media.bytes[0x80..0xa0].copy_from_slice(&MPC1);
        assert_eq!(load_from(&mut media), Ok(Some(FIRST)));
        assert_eq!(load_touch_from(&mut media), Ok(None));
        let mut blank = Mock::new();
        save_to(&mut blank, FIRST).unwrap();
        assert_eq!(blank.bytes[0x80..0xa0], MPC1);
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
            media.populate(0, 0, invalid);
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
        media.populate(0, u32::MAX, FIRST);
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
    const TOUCH_FIRST: TouchPoints = [(240, 360), (3810, 390), (3770, 3700), (250, 3670)];
    const TOUCH_SECOND: TouchPoints = [(16, 4080), (2000, 2000), (4000, 18), (3500, 300)];

    #[test]
    fn touchscreen_and_motion_records_rotate_independently() {
        let mut media = Mock::new();
        media.bytes[3] = 0x12;
        media.bytes[0xcf] = 0x34;
        save_to(&mut media, FIRST).unwrap();
        let before = media.bytes;
        assert_eq!(load_touch_from(&mut media), Ok(None));
        save_touch_to(&mut media, TOUCH_FIRST).unwrap();
        assert_eq!(load_touch_from(&mut media), Ok(Some(TOUCH_FIRST)));
        let writes = media.writes;
        save_touch_to(&mut media, TOUCH_FIRST).unwrap();
        assert_eq!(media.writes, writes);
        save_touch_to(&mut media, TOUCH_SECOND).unwrap();
        assert_eq!(load_touch_from(&mut media), Ok(Some(TOUCH_SECOND)));
        assert_eq!(load_from(&mut media), Ok(Some(FIRST)));
        assert_eq!(&media.bytes[..0x40], &before[..0x40]);
        assert_eq!(&media.bytes[0x80..], &before[0x80..]);
        let before = media.bytes;
        save_to(&mut media, SECOND).unwrap();
        assert_eq!(&media.bytes[..0x80], &before[..0x80]);
        assert_eq!(&media.bytes[0xc0..], &before[0xc0..]);
        assert_eq!(load_from(&mut media), Ok(Some(SECOND)));
        assert_eq!(load_touch_from(&mut media), Ok(Some(TOUCH_SECOND)));
        media.bytes[0x60 + 14] ^= 1;
        assert_eq!(load_touch_from(&mut media), Ok(Some(TOUCH_FIRST)));
        assert_eq!(load_from(&mut media), Ok(Some(SECOND)));
    }

    #[test]
    fn touchscreen_rejects_out_of_range_and_protects_foreign_slots() {
        let mut media = Mock::new();
        for invalid in [
            [(15, 240), (100, 200), (1010, 2700), (3900, 3600)],
            [(240, 4081), (100, 200), (1010, 2700), (3900, 3600)],
        ] {
            assert_eq!(
                save_touch_to(&mut media, invalid),
                Err(HalError::InvalidChannel)
            );
            assert_eq!(media.writes, 0);
            let mut corrupt = encode(
                Format::Touch,
                Entry {
                    sequence: 0,
                    payload: encode_points(invalid),
                },
            );
            corrupt[COMMIT_OFFSET] = COMMITTED;
            media.bytes[0x40..0x60].copy_from_slice(&corrupt);
            assert_eq!(load_touch_from(&mut media), Err(HalError::ProtocolError));
        }
        media = Mock::new();
        media.bytes[0x40..0x44].copy_from_slice(b"MPC1");
        let foreign = media.bytes;
        assert_eq!(load_touch_from(&mut media), Err(HalError::ProtocolError));
        save_touch_to(&mut media, TOUCH_FIRST).unwrap();
        assert_eq!(&media.bytes[0x40..0x60], &foreign[0x40..0x60]);
        let before = media.bytes;
        assert_eq!(
            save_touch_to(&mut media, TOUCH_SECOND),
            Err(HalError::ProtocolError)
        );
        assert_eq!(media.bytes, before);
    }

    #[test]
    fn touchscreen_survives_interruption_at_every_byte_without_affecting_motion() {
        for existing in [0, 1, 2] {
            let mut original = Mock::new();
            save_to(&mut original, FIRST).unwrap();
            if existing >= 1 {
                save_touch_to(&mut original, TOUCH_FIRST).unwrap();
            }
            if existing >= 2 {
                save_touch_to(&mut original, TOUCH_SECOND).unwrap();
            }
            let previous = load_touch_from(&mut original).unwrap();
            let new = if existing == 2 {
                TOUCH_FIRST
            } else {
                TOUCH_SECOND
            };
            let mut completed = original.clone();
            save_touch_to(&mut completed, new).unwrap();
            for fail in original.writes..completed.writes {
                let mut torn = original.clone();
                torn.fail_after = Some(fail);
                assert_eq!(save_touch_to(&mut torn, new), Err(HalError::Timeout));
                assert_eq!(
                    load_touch_from(&mut torn),
                    Ok(previous),
                    "cut after {fail} bytes"
                );
                assert_eq!(load_from(&mut torn), Ok(Some(FIRST)));
                assert_eq!(&torn.bytes[0x80..], &original.bytes[0x80..]);
                torn.fail_after = None;
                save_touch_to(&mut torn, new).unwrap();
                assert_eq!(load_touch_from(&mut torn), Ok(Some(new)));
                assert_eq!(&torn.bytes[0x80..], &original.bytes[0x80..]);
            }
        }
    }

    fn panel_preferences(theme: u8, brightness: u8) -> Preferences {
        Preferences::decode(&[
            theme, 4, brightness, 1, 0, 0, 1, 7, 30, 15, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff,
        ])
        .unwrap()
    }

    #[test]
    fn settings_round_trip_without_wear_or_calibration_changes() {
        let mut media = Mock::new();
        // Preserve foreign board bytes and both generations of calibration.
        media.bytes[0xc8] = 0x42;
        media.bytes[0xff] = 0x19;
        save_to(&mut media, FIRST).unwrap();
        save_to(&mut media, SECOND).unwrap();
        save_touch_to(&mut media, TOUCH_FIRST).unwrap();
        let before = media.bytes;
        let first = panel_preferences(2, 30);
        let second = panel_preferences(1, 95);
        assert_eq!(load_preferences_from(&mut media), Ok(None));
        save_preferences_to(&mut media, first).unwrap();
        assert_eq!(load_preferences_from(&mut media), Ok(Some(first)));
        assert_eq!(&media.bytes[0..4], b"PCF1");
        let writes = media.writes;
        save_preferences_to(&mut media, first).unwrap();
        assert_eq!(media.writes, writes);
        save_preferences_to(&mut media, second).unwrap();
        assert_eq!(load_preferences_from(&mut media), Ok(Some(second)));
        assert_eq!(&media.bytes[0x20..0x24], b"PCF1");
        media.bytes[0x2a] ^= 1;
        assert_eq!(load_preferences_from(&mut media), Ok(Some(first)));
        assert_eq!(&media.bytes[0x40..], &before[0x40..]);
        assert_eq!(load_from(&mut media), Ok(Some(SECOND)));
        assert_eq!(load_touch_from(&mut media), Ok(Some(TOUCH_FIRST)));
    }

    #[test]
    fn settings_survive_each_interrupted_byte_program_and_reject_foreign_data() {
        let first = panel_preferences(2, 30);
        let second = panel_preferences(1, 95);
        for existing in [0, 1, 2] {
            let mut original = Mock::new();
            if existing >= 1 {
                save_preferences_to(&mut original, first).unwrap();
            }
            if existing >= 2 {
                save_preferences_to(&mut original, second).unwrap();
            }
            let previous = load_preferences_from(&mut original).unwrap();
            let next = if existing == 2 { first } else { second };
            let mut completed = original.clone();
            save_preferences_to(&mut completed, next).unwrap();
            for fail in original.writes..completed.writes {
                let mut torn = original.clone();
                torn.fail_after = Some(fail);
                assert_eq!(save_preferences_to(&mut torn, next), Err(HalError::Timeout));
                assert_eq!(
                    load_preferences_from(&mut torn),
                    Ok(previous),
                    "cut after {fail} bytes"
                );
                torn.fail_after = None;
                save_preferences_to(&mut torn, next).unwrap();
                assert_eq!(load_preferences_from(&mut torn), Ok(Some(next)));
                assert_eq!(&torn.bytes[0x40..], &original.bytes[0x40..]);
            }
        }

        let mut media = Mock::new();
        media.bytes[..4].copy_from_slice(b"PCF2");
        let foreign = media.bytes;
        assert_eq!(
            load_preferences_from(&mut media),
            Err(HalError::ProtocolError)
        );
        save_preferences_to(&mut media, first).unwrap();
        assert_eq!(&media.bytes[..0x20], &foreign[..0x20]);
        assert_eq!(
            save_preferences_to(&mut media, second),
            Err(HalError::ProtocolError)
        );
        assert_eq!(load_preferences_from(&mut media), Ok(Some(first)));
    }

    #[test]
    fn brightness_patch_preserves_other_preferences_and_every_calibration() {
        let mut media = Mock::new();
        let before = panel_preferences(2, 30);
        let after = before.with_brightness(12);
        save_to(&mut media, FIRST).unwrap();
        save_touch_to(&mut media, TOUCH_FIRST).unwrap();
        save_preferences_to(&mut media, before).unwrap();
        let calibration = media.bytes[0x40..].to_vec();
        let mut reference = media.clone();
        let mut plan = prepare_brightness(&mut reference, 12).unwrap().unwrap();
        while !plan.step(&mut reference).unwrap() {}
        let writes = reference.writes - media.writes;
        assert_eq!(load_preferences_from(&mut reference), Ok(Some(after)));

        // Every interrupted byte leaves the previous committed setpoint
        // available, and a successful retry can recover the new target.
        for cut in 0..writes {
            let mut torn = media.clone();
            torn.fail_after = Some(media.writes + cut);
            let mut plan = prepare_brightness(&mut torn, 12).unwrap().unwrap();
            loop {
                match plan.step(&mut torn) {
                    Ok(false) => {}
                    Err(HalError::Timeout) => break,
                    other => panic!("unexpected {other:?}"),
                }
            }
            assert_eq!(load_preferences_from(&mut torn), Ok(Some(before)));
            assert_eq!(&torn.bytes[0x40..], calibration.as_slice());
            torn.fail_after = None;
            let mut retry = prepare_brightness(&mut torn, 12).unwrap().unwrap();
            while !retry.step(&mut torn).unwrap() {}
            assert_eq!(load_preferences_from(&mut torn), Ok(Some(after)));
            let committed = torn.bytes;
            assert!(prepare_brightness(&mut torn, 12).unwrap().is_none());
            assert_eq!(torn.bytes, committed);
            assert_eq!(&torn.bytes[0x40..], calibration.as_slice());
        }
    }

    #[test]
    fn panel_shell_save_and_boot_restore_use_same_preference_record() {
        use crate::{
            inputs::{CpuTemperature, ExtraInputs, IrFrame, Pa1Mode},
            peripherals::{LightOutputs, PeripheralTask, Ports, TouchSample, TouchScreen},
            rtc::SoftwareClock,
            sensing::Sensors,
            Panel,
        };
        use gienah_os_core::{hal::I2cBus, periodic::PeriodicTask};
        use std::{boxed::Box, string::String};

        struct Bus(Mock);
        impl I2cBus for Bus {
            fn write(&mut self, addr: u8, bytes: &[u8]) -> Result<(), HalError> {
                assert_eq!(addr, EEPROM);
                assert_eq!(bytes.len(), 2);
                self.0.write_byte(bytes[0], bytes[1])
            }
            fn read(&mut self, _: u8, _: &mut [u8]) -> Result<(), HalError> {
                Err(HalError::Unsupported)
            }
            fn write_read(&mut self, addr: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError> {
                assert_eq!(addr, EEPROM);
                assert_eq!(wr.len(), 1);
                self.0.read(wr[0], rd)
            }
        }

        struct Inputs;
        impl ExtraInputs for Inputs {
            fn pa1_mode(&self) -> Pa1Mode {
                Pa1Mode::Potentiometer
            }
            fn set_pa1_mode(&mut self, _: Pa1Mode) -> Result<(), HalError> {
                Ok(())
            }
            fn read_cpu_temperature(&mut self) -> Result<CpuTemperature, HalError> {
                Err(HalError::Unsupported)
            }
            fn read_potentiometer(&mut self) -> Result<u16, HalError> {
                Ok(1024)
            }
            fn read_touch(&mut self) -> Result<bool, HalError> {
                Ok(false)
            }
            fn ir_online(&self) -> bool {
                false
            }
            fn poll_ir(&mut self) -> Option<IrFrame> {
                None
            }
        }
        struct Touch;
        impl TouchScreen for Touch {
            const DEFAULT_POINTS: [(u16, u16); 4] = TOUCH_FIRST;
            fn sample(&mut self) -> TouchSample {
                TouchSample::Up
            }
        }
        struct Outputs;
        impl LightOutputs for Outputs {
            fn write(&mut self, _: &[[u8; 3]; 25], _: u8) -> Result<(), HalError> {
                Ok(())
            }
        }

        type Task = PeripheralTask<SoftwareClock, Inputs, Touch, Outputs>;
        fn boot(bus: DeviceHandle) -> (Task, &'static Sensors) {
            let panel = Box::leak(Box::new(Panel::new()));
            let sensors = Box::leak(Box::new(Sensors::new()));
            let task = Task::new(panel, sensors, |_, _| Some(true));
            task.attach(
                Ports {
                    clock: SoftwareClock,
                    inputs: Inputs,
                    touch: Touch,
                    lights: Outputs,
                },
                bus,
                None,
            );
            task.step(0);
            (task, sensors)
        }
        fn io(task: &Task, args: &str) -> String {
            let mut out = String::new();
            task.command(args, &mut out);
            out
        }
        fn rtc(task: &Task, args: &str) -> String {
            let mut out = String::new();
            task.rtc_command(args, &mut out);
            out
        }

        let mut media = Mock::new();
        save_touch_to(&mut media, TOUCH_FIRST).unwrap();
        save_to(&mut media, FIRST).unwrap();
        let bus = device::register_i2c_named(
            "panel-preferences-test",
            "mock-eeprom",
            Box::leak(Box::new(Bus(media))),
        )
        .unwrap();
        let (task, sensors) = boot(bus);
        assert!(io(&task, "config status").contains("config store=empty theme=auto"));
        assert!(io(&task, "status").contains("touch=eeprom"));
        sensors.set_theme(Some(true));
        io(&task, "mode breathe");
        io(&task, "brightness 37");
        io(&task, "pause");
        io(&task, "layout snake");
        io(&task, "bar 0x55");
        assert!(rtc(&task, "alarm 07:30:15").contains("alarm=07:30:15 enabled=on"));
        let saved = io(&task, "config save");
        assert!(saved.contains("config store=saved theme=dark mode=3 brightness=37 running=false layout=snake bar=Fixed(85)"), "{saved}");
        assert!(saved.contains("alarm=07:30:15 enabled=true"));
        assert!(io(&task, "config defaults")
            .contains("config store=defaults-ram theme=auto mode=4 brightness=58 running=true"));
        assert!(io(&task, "config status").contains("config store=modified theme=auto"));
        assert!(io(&task, "config load")
            .contains("config store=loaded theme=dark mode=3 brightness=37 running=false"));
        assert!(sensors.snapshot().dark && !sensors.snapshot().automatic);

        // Reconstruct the complete app runtime over the same EEPROM, just
        // as on a subsequent boot. No manual load command is needed.
        let (rebooted, sensors) = boot(bus);
        assert!(io(&rebooted, "config status").contains(
            "config store=saved theme=dark mode=3 brightness=37 running=false layout=snake"
        ));
        assert!(sensors.snapshot().dark && !sensors.snapshot().automatic);
        assert!(rtc(&rebooted, "status").contains("alarm=07:30:15 enabled=on"));
        assert!(io(&rebooted, "status").contains("touch=eeprom"));
        assert_eq!(load(bus), Ok(Some(FIRST)));
        assert_eq!(load_touch(bus), Ok(Some(TOUCH_FIRST)));

        // A local shell setpoint and a newer remote command use the same
        // deferred save. Uncommitted local mode changes must stay in RAM.
        let original = load_preferences(bus).unwrap().unwrap();
        io(&rebooted, "mode on");
        io(&rebooted, "brightness 42");
        assert_eq!(rebooted.set_brightness(12), Ok(12));
        assert!(io(&rebooted, "status").contains("brightness_store=pending"));
        let now = gienah_os_core::kernel::tick_count();
        for elapsed in (0..1000).step_by(10) {
            rebooted.step(now.wrapping_add(elapsed));
        }
        assert_eq!(load_preferences(bus), Ok(Some(original)));
        for elapsed in (1000..1600).step_by(10) {
            rebooted.step(now.wrapping_add(elapsed));
        }
        assert_eq!(
            load_preferences(bus),
            Ok(Some(original.with_brightness(12)))
        );
        assert!(io(&rebooted, "status").contains("brightness_store=saved"));
        let (again, _) = boot(bus);
        assert!(io(&again, "config status").contains("mode=3 brightness=12"));

        // The continuously sampled potentiometer does not wear EEPROM.
        io(&rebooted, "knob on");
        for elapsed in (2000..7000).step_by(10) {
            rebooted.step(now.wrapping_add(elapsed));
        }
        assert!(io(&rebooted, "status").contains("brightness_store=knob-live"));
        assert_eq!(
            load_preferences(bus),
            Ok(Some(original.with_brightness(12)))
        );
        // Disabling follow turns its current value into a fixed preference.
        io(&rebooted, "knob off");
        for elapsed in (7000..7600).step_by(10) {
            rebooted.step(now.wrapping_add(elapsed));
        }
        assert_eq!(
            load_preferences(bus),
            Ok(Some(original.with_brightness(25)))
        );
        assert_eq!(load(bus), Ok(Some(FIRST)));
        assert_eq!(load_touch(bus), Ok(Some(TOUCH_FIRST)));
        device::detach(bus, Timeout::Immediate).unwrap();
    }
}
