//! On-media format v1. A separate intent record identifies an interrupted
//! first commit. Verify the staged payload and write the header magic
//! last as the commit marker. Older committed v1 records remain readable.
use super::*;
use gienah_bootloader::image::Crc32;

const HEADER: u32 = 16;
const MAGIC: [u8; 4] = *b"GNF1";
const INTENT: [u8; 8] = *b"GIENAHFS";
const INTENT_OFFSET: u32 = HEADER + VOLUME_BYTES as u32;
const RECORD_BYTES: u32 = INTENT_OFFSET + INTENT.len() as u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Commit {
    slot: usize,
    sequence: u32,
    crc: u32,
}

#[derive(Clone, Copy)]
enum Record {
    Blank,
    Incomplete,
    /// A recognized filesystem record whose contents are corrupt.
    Invalid,
    /// Unrecognized non-erased data must never be automatically overwritten.
    Foreign,
    Valid(Commit),
}

fn read(media: &mut dyn FlashStorage, offset: u32, data: &mut [u8]) -> Result<(), Error> {
    media.read(offset, data).map_err(|_| Error::Media)
}

fn addresses(media: &dyn FlashStorage) -> Result<([u32; 2], u32), Error> {
    let layout = storage::Layout::inspect(media).map_err(|_| Error::Media)?;
    if layout.sector < RECORD_BYTES {
        return Err(Error::Media);
    }
    layout
        .files
        .map(|r| ([r[0].start, r[1].start], layout.sector))
        .ok_or(Error::Media)
}

fn erased(bytes: &[u8]) -> bool {
    bytes.iter().all(|b| *b == 0xff)
}

/// A torn NOR program can only have changed a subset of the bits that
/// would be programmed by the intended marker. Unknown zero bits mean
/// this is not a recognizable interrupted marker.
fn partial_marker(actual: &[u8], expected: &[u8]) -> bool {
    actual.len() == expected.len() && actual.iter().zip(expected).all(|(a, e)| a & e == *e)
}

fn unused_tail_blank(media: &mut dyn FlashStorage, base: u32, sector: u32) -> Result<bool, Error> {
    let mut buf = [0; 64];
    let mut offset = RECORD_BYTES;
    while offset < sector {
        let n = (sector - offset).min(buf.len() as u32) as usize;
        read(media, base + offset, &mut buf[..n])?;
        if !erased(&buf[..n]) {
            return Ok(false);
        }
        offset += n as u32;
    }
    Ok(true)
}

fn inspect(
    media: &mut dyn FlashStorage,
    base: u32,
    slot: usize,
    sector: u32,
) -> Result<Record, Error> {
    let mut h = [0; 16];
    read(media, base, &mut h)?;
    let mut intent = [0; INTENT.len()];
    read(media, base + INTENT_OFFSET, &mut intent)?;
    let mut blank = erased(&h);
    let mut crc = Crc32::new();
    // Compare the candidate CRC as if the final magic were programmed.
    crc.update(&MAGIC);
    crc.update(&h[4..12]);
    let mut buf = [0; 64];
    for pos in (0..VOLUME_BYTES).step_by(buf.len()) {
        let n = buf.len().min(VOLUME_BYTES - pos);
        read(media, base + HEADER + pos as u32, &mut buf[..n])?;
        crc.update(&buf[..n]);
        blank &= erased(&buf[..n]);
    }
    let crc = crc.finish();
    let checksum_valid =
        h[8..12] == (VOLUME_BYTES as u32).to_le_bytes() && h[12..] == crc.to_le_bytes();
    if h[..4] == MAGIC {
        // Existing committed v1 images did not have the intent marker.
        return Ok(if checksum_valid && (intent == INTENT || erased(&intent)) {
            Record::Valid(Commit {
                slot,
                sequence: u32::from_le_bytes(h[4..8].try_into().unwrap()),
                crc,
            })
        } else if intent == INTENT || erased(&intent) {
            Record::Invalid
        } else {
            Record::Foreign
        });
    }
    let record = if blank && erased(&intent) {
        Record::Blank
    } else if blank && partial_marker(&intent, &INTENT) {
        // Nothing else may have been written before the intent was durable.
        Record::Incomplete
    } else if intent == INTENT {
        // No commit magic yet: the staged payload may be torn. A partial
        // commit magic is only written after verifying the entire payload.
        if erased(&h[..4]) || (partial_marker(&h[..4], &MAGIC) && checksum_valid) {
            Record::Incomplete
        } else {
            Record::Invalid
        }
    } else {
        Record::Foreign
    };
    if matches!(record, Record::Blank | Record::Incomplete)
        && !unused_tail_blank(media, base, sector)?
    {
        return Ok(Record::Foreign);
    }
    Ok(record)
}

fn records(
    media: &mut dyn FlashStorage,
    bases: [u32; 2],
    sector: u32,
) -> Result<[Record; 2], Error> {
    Ok([
        inspect(media, bases[0], 0, sector)?,
        inspect(media, bases[1], 1, sector)?,
    ])
}

fn latest(records: [Record; 2]) -> Result<Option<Commit>, Error> {
    use Record::*;
    match (records[0], records[1]) {
        (Valid(a), Valid(b)) => Ok(Some(if b.sequence.wrapping_sub(a.sequence) as i32 > 0 {
            b
        } else {
            a
        })),
        (Valid(c), _) | (_, Valid(c)) => Ok(Some(c)),
        (Blank | Incomplete, Blank | Incomplete) => Ok(None),
        _ => Err(Error::Corrupt),
    }
}

fn verify_staged(
    media: &mut dyn FlashStorage,
    base: u32,
    header: &[u8; 16],
    bytes: &[u8],
) -> Result<(), Error> {
    let mut h = [0; 16];
    read(media, base, &mut h)?;
    let mut intent = [0; INTENT.len()];
    read(media, base + INTENT_OFFSET, &mut intent)?;
    if !erased(&h[..4]) || h[4..] != header[4..] || intent != INTENT {
        return Err(Error::Media);
    }
    let mut buf = [0; 64];
    let chunk_len = buf.len();
    for (index, chunk) in bytes.chunks(chunk_len).enumerate() {
        read(
            media,
            base + HEADER + (index * chunk_len) as u32,
            &mut buf[..chunk.len()],
        )?;
        if buf[..chunk.len()] != *chunk {
            return Err(Error::Media);
        }
    }
    Ok(())
}

impl Volume {
    pub fn mount_flash(&mut self, media: &mut dyn FlashStorage) -> Result<(), Error> {
        if self.medium.is_some() {
            return Err(Error::Busy);
        }
        let (bases, sector) = addresses(media)?;
        let current = latest(records(media, bases, sector)?)?;
        if let Some(commit) = current {
            let base = bases[commit.slot];
            read(media, base + HEADER, &mut self.bytes)?;
            // Verify the copy that will actually be served, before exposing it.
            if self.header(commit.sequence)[12..] != commit.crc.to_le_bytes() {
                return Err(Error::Corrupt);
            }
            for i in 0..FILES {
                let e = self.entry(i);
                let name_len = e[0] as usize;
                if name_len == 0 && e[1] == 0 {
                    continue;
                }
                if name_len > NAME_BYTES
                    || e[1] as usize > FILE_BYTES
                    || !valid_name(&e[4..4 + name_len])
                {
                    return Err(Error::Corrupt);
                }
                let name = core::str::from_utf8(&e[4..4 + name_len]).map_err(|_| Error::Corrupt)?;
                if self.lookup(name) != Some(i) {
                    return Err(Error::Corrupt);
                }
            }
        } else {
            self.bytes.fill(0);
        }
        self.mount = next_mount()?;
        self.current = current;
        self.medium = Some(Medium::Flash);
        self.dirty = false;
        Ok(())
    }

    fn header(&self, sequence: u32) -> [u8; 16] {
        let mut h = [0; 16];
        h[0..4].copy_from_slice(&MAGIC);
        h[4..8].copy_from_slice(&sequence.to_le_bytes());
        h[8..12].copy_from_slice(&(VOLUME_BYTES as u32).to_le_bytes());
        let mut crc = Crc32::new();
        crc.update(&h[..12]);
        crc.update(&self.bytes);
        h[12..].copy_from_slice(&crc.finish().to_le_bytes());
        h
    }

    pub fn sync_flash(&mut self, media: &mut dyn FlashStorage) -> Result<(), Error> {
        if self.medium != Some(Medium::Flash) {
            return Err(Error::NotMounted);
        }
        if !self.dirty {
            return Ok(());
        }
        let (bases, sector) = addresses(media)?;
        let _wake = crate::power::stay_awake();
        let state = records(media, bases, sector)?;
        let actual = latest(state)?;
        let sequence = self.current.map_or(1, |c| c.sequence.wrapping_add(1));
        let header = self.header(sequence);
        // On a first-commit retry prefer the other blank sector, retaining
        // the original intent record until a complete commit is durable.
        let slot = if let Some(c) = self.current {
            1 - c.slot
        } else if let Some(c) = actual {
            c.slot // permit an idempotent retry if final readback had failed
        } else if matches!(state[0], Record::Blank) {
            0
        } else if matches!(state[1], Record::Blank) {
            1
        } else {
            0
        };
        let next = Commit {
            slot,
            sequence,
            crc: u32::from_le_bytes(header[12..].try_into().unwrap()),
        };
        if actual != self.current && actual != Some(next) {
            return Err(Error::Media);
        }
        if actual != Some(next) {
            let target = bases[slot];
            // A recognized older commit does not authorize erasing other
            // contents outside its record. Blank and incomplete sectors
            // have already been checked by inspect().
            if matches!(state[slot], Record::Foreign)
                || (matches!(state[slot], Record::Valid(_) | Record::Invalid)
                    && !unused_tail_blank(media, target, sector)?)
            {
                return Err(Error::Corrupt);
            }
            media.erase_sector(target).map_err(|_| Error::Media)?;
            media
                .write(target + INTENT_OFFSET, &INTENT)
                .map_err(|_| Error::Media)?;
            media
                .write(target + HEADER, &self.bytes)
                .map_err(|_| Error::Media)?;
            media
                .write(target + 4, &header[4..])
                .map_err(|_| Error::Media)?;
            verify_staged(media, target, &header, &self.bytes)?;
            media
                .write(target, &header[..4])
                .map_err(|_| Error::Media)?;
            if !matches!(inspect(media, target, slot, sector)?, Record::Valid(c) if c == next) {
                return Err(Error::Media);
            }
        }
        self.current = Some(next);
        self.dirty = false;
        Ok(())
    }
}
