//! Two-page boot metadata journal. Erase the inactive page, write its body,
//! then program the commit magic. A reset between those operations leaves the
//! preceding record available. Storage must use distinct, independently erasable pages.

use crate::{crc32, BootState, Slot, Trial};

pub const JOURNAL_RECORD_BYTES: usize = 32;
const MAGIC: [u8; 4] = *b"GNBJ";
const FORMAT_VERSION: u8 = 1;

pub trait JournalStorage {
    type Error;

    /// Read the first 32 bytes of journal page 0 or 1.
    fn read(
        &mut self,
        page: usize,
        record: &mut [u8; JOURNAL_RECORD_BYTES],
    ) -> Result<(), Self::Error>;

    fn erase(&mut self, page: usize) -> Result<(), Self::Error>;

    /// Program an aligned range of a journal page. Flash implementations must only program
    /// erased bits and must not silently overwrite any neighboring bytes or pages.
    fn program(&mut self, page: usize, offset: usize, bytes: &[u8]) -> Result<(), Self::Error>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub sequence: u32,
    pub state: BootState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalError<E> {
    Storage(E),
    Corrupt,
    Conflict,
    Verification,
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn slot(byte: u8) -> Option<Slot> {
    match byte {
        0 => Some(Slot::A),
        1 => Some(Slot::B),
        _ => None,
    }
}

impl Record {
    pub fn encode(self) -> [u8; JOURNAL_RECORD_BYTES] {
        let mut bytes = [0u8; JOURNAL_RECORD_BYTES];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[8] = self.state.active as u8;
        bytes[9] = 0xFF;
        if let Some(trial) = self.state.trial {
            bytes[9] = trial.slot as u8;
            bytes[10] = u8::from(trial.attempted);
            bytes[16..20].copy_from_slice(&trial.image_crc.to_le_bytes());
        }
        bytes[11] = FORMAT_VERSION;
        bytes[12..16].copy_from_slice(&self.state.active_crc.to_le_bytes());
        let checksum = crc32(&bytes[..28]);
        bytes[28..].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8; JOURNAL_RECORD_BYTES]) -> Option<Self> {
        if bytes[..4] != MAGIC
            || bytes[11] != FORMAT_VERSION
            || word(bytes, 20) != 0
            || word(bytes, 24) != 0
            || word(bytes, 28) != crc32(&bytes[..28])
        {
            return None;
        }

        let active = slot(bytes[8])?;
        let trial = if bytes[9] == 0xFF {
            if bytes[10] != 0 || word(bytes, 16) != 0 {
                return None;
            }
            None
        } else {
            let pending = slot(bytes[9])?;
            if pending == active || bytes[10] > 1 {
                return None;
            }
            Some(Trial {
                slot: pending,
                attempted: bytes[10] == 1,
                image_crc: word(bytes, 16),
            })
        };

        Some(Self {
            sequence: word(bytes, 4),
            state: BootState {
                active,
                active_crc: word(bytes, 12),
                trial,
            },
        })
    }
}

pub struct Journal<S: JournalStorage> {
    storage: S,
}

impl<S: JournalStorage> Journal<S> {
    pub fn new(storage: S) -> Self {
        Self { storage }
    }

    pub fn into_storage(self) -> S {
        self.storage
    }

    fn latest(&mut self) -> Result<Option<(usize, Record)>, JournalError<S::Error>> {
        let mut a = [0; JOURNAL_RECORD_BYTES];
        let mut b = [0; JOURNAL_RECORD_BYTES];
        self.storage
            .read(0, &mut a)
            .map_err(JournalError::Storage)?;
        self.storage
            .read(1, &mut b)
            .map_err(JournalError::Storage)?;

        match (Record::decode(&a), Record::decode(&b)) {
            (Some(r), None) => Ok(Some((0, r))),
            (None, Some(r)) => Ok(Some((1, r))),
            (None, None) if a.iter().all(|&x| x == 0xFF) && b.iter().all(|&x| x == 0xFF) => {
                Ok(None)
            }
            (None, None) => Err(JournalError::Corrupt),
            (Some(a), Some(b)) => {
                let distance = a.sequence.wrapping_sub(b.sequence);
                if distance == 0 {
                    if a == b {
                        Ok(Some((0, a)))
                    } else {
                        Err(JournalError::Conflict)
                    }
                } else if distance == 1 {
                    Ok(Some((0, a)))
                } else if distance == u32::MAX {
                    Ok(Some((1, b)))
                } else {
                    Err(JournalError::Conflict)
                }
            }
        }
    }

    pub fn load(&mut self) -> Result<Option<Record>, JournalError<S::Error>> {
        Ok(self.latest()?.map(|(_, r)| r))
    }

    /// Publish new state, keeping the last complete record intact during programming.
    /// The initial factory record should be packaged into both flash and emulation images;
    /// loss of power during first-ever initialization is intentionally fail-closed.
    pub fn commit(&mut self, state: BootState) -> Result<Record, JournalError<S::Error>> {
        let (page, sequence) = match self.latest()? {
            Some((present, previous)) => (1 - present, previous.sequence.wrapping_add(1)),
            None => (0, 0),
        };
        let record = Record { sequence, state };
        let bytes = record.encode();
        if Record::decode(&bytes) != Some(record) {
            return Err(JournalError::Verification);
        }

        self.storage.erase(page).map_err(JournalError::Storage)?;
        self.storage
            .program(page, 4, &bytes[4..])
            .map_err(JournalError::Storage)?;
        self.storage
            .program(page, 0, &bytes[..4])
            .map_err(JournalError::Storage)?;

        let mut readback = [0; JOURNAL_RECORD_BYTES];
        self.storage
            .read(page, &mut readback)
            .map_err(JournalError::Storage)?;
        if Record::decode(&readback) != Some(record) {
            return Err(JournalError::Verification);
        }
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BootDecision;

    #[derive(Clone)]
    struct SimulatedNor {
        pages: [[u8; 64]; 2],
        // Interrupt simulated NOR operations after doing this many byte writes.
        remaining: Option<usize>,
    }

    impl SimulatedNor {
        fn new() -> Self {
            Self {
                pages: [[0xFF; 64]; 2],
                remaining: None,
            }
        }

        fn consume_byte(&mut self) -> Result<(), ()> {
            if let Some(left) = &mut self.remaining {
                if *left == 0 {
                    return Err(());
                }
                *left -= 1;
            }
            Ok(())
        }
    }

    impl JournalStorage for SimulatedNor {
        type Error = ();

        fn read(&mut self, page: usize, record: &mut [u8; JOURNAL_RECORD_BYTES]) -> Result<(), ()> {
            record.copy_from_slice(&self.pages[page][..JOURNAL_RECORD_BYTES]);
            Ok(())
        }

        fn erase(&mut self, page: usize) -> Result<(), ()> {
            for i in 0..self.pages[page].len() {
                self.consume_byte()?;
                self.pages[page][i] = 0xFF;
            }
            Ok(())
        }

        fn program(&mut self, page: usize, offset: usize, bytes: &[u8]) -> Result<(), ()> {
            for (i, &byte) in bytes.iter().enumerate() {
                self.consume_byte()?;
                let stored = &mut self.pages[page][offset + i];
                assert_eq!(*stored & byte, byte);
                *stored = byte;
            }
            Ok(())
        }
    }

    #[test]
    fn journal_survives_each_power_cut_during_erase_and_program() {
        let active = BootState::factory(Slot::A, 1);
        let pending = active.schedule_trial(Slot::B, 2).unwrap();
        let mut journal = Journal::new(SimulatedNor::new());
        assert_eq!(journal.load().unwrap(), None);
        journal.commit(active).unwrap();
        journal.commit(pending).unwrap();
        let storage = journal.into_storage();

        let attempted = pending
            .prepare_boot([Some(1), Some(2)])
            .unwrap()
            .persist
            .unwrap();

        // Cut every byte of page erase, record body, and final magic programming.
        for cut in 0..=96 {
            let mut faulty = storage.clone();
            faulty.remaining = Some(cut);
            let mut j = Journal::new(faulty);
            let _ = j.commit(attempted);
            let mut rebooted_storage = j.into_storage();
            rebooted_storage.remaining = None;
            let mut rebooted = Journal::new(rebooted_storage);
            let record = rebooted.load().unwrap().unwrap();
            if cut == 96 {
                assert_eq!(record.state, attempted);
                assert_eq!(
                    record
                        .state
                        .prepare_boot([Some(1), Some(2)])
                        .unwrap()
                        .decision,
                    BootDecision::Rollback(Slot::A),
                );
            } else {
                assert_eq!(record.state, pending);
            }
        }
    }

    #[test]
    fn power_cut_during_confirmation_keeps_trial_unconfirmed_or_commits_fully() {
        let active = BootState::factory(Slot::A, 1);
        let pending = active.schedule_trial(Slot::B, 2).unwrap();
        let attempted = pending
            .prepare_boot([Some(1), Some(2)])
            .unwrap()
            .persist
            .unwrap();
        let confirmed = attempted.confirm_boot(Slot::B, 2).unwrap();

        let mut j = Journal::new(SimulatedNor::new());
        j.commit(active).unwrap();
        j.commit(pending).unwrap();
        j.commit(attempted).unwrap();
        let storage = j.into_storage();
        for cut in 0..=96 {
            let mut faulty = storage.clone();
            faulty.remaining = Some(cut);
            let mut j = Journal::new(faulty);
            let _ = j.commit(confirmed);
            let record = j.load().unwrap().unwrap();
            let decision = record
                .state
                .prepare_boot([Some(1), Some(2)])
                .unwrap()
                .decision;
            assert_eq!(
                decision,
                if cut == 96 {
                    BootDecision::Confirmed(Slot::B)
                } else {
                    BootDecision::Rollback(Slot::A)
                },
            );
        }
    }

    #[test]
    fn interrupted_trial_request_or_rollback_preserves_valid_selection() {
        let active = BootState::factory(Slot::A, 1);
        let pending = active.schedule_trial(Slot::B, 2).unwrap();
        let attempted = pending
            .prepare_boot([Some(1), Some(2)])
            .unwrap()
            .persist
            .unwrap();

        let mut journal = Journal::new(SimulatedNor::new());
        journal.commit(active).unwrap();
        let initial = journal.into_storage();

        // A failed trial request cannot invalidate the previously confirmed slot.
        for cut in 0..=96 {
            let mut media = initial.clone();
            media.remaining = Some(cut);
            let mut journal = Journal::new(media);
            let _ = journal.commit(pending);
            let restored = journal.load().unwrap().unwrap().state;
            assert_eq!(restored, if cut == 96 { pending } else { active });
        }

        let mut journal = Journal::new(initial);
        journal.commit(pending).unwrap();
        journal.commit(attempted).unwrap();
        let before_rollback = journal.into_storage();

        // Once a trial was attempted, no interrupted rollback may retry it.
        for cut in 0..=96 {
            let mut media = before_rollback.clone();
            media.remaining = Some(cut);
            let mut journal = Journal::new(media);
            let _ = journal.commit(active);
            let restored = journal.load().unwrap().unwrap().state;
            let decision = restored.prepare_boot([Some(1), Some(2)]).unwrap().decision;
            assert_eq!(
                decision,
                if cut == 96 {
                    BootDecision::Confirmed(Slot::A)
                } else {
                    BootDecision::Rollback(Slot::A)
                }
            );
        }
    }

    #[test]
    fn corrupt_record_uses_other_valid_page_and_sequence_wraps() {
        let state = BootState::factory(Slot::A, 1);
        let mut storage = SimulatedNor::new();
        let record = Record {
            sequence: u32::MAX,
            state,
        };
        storage.pages[0][..JOURNAL_RECORD_BYTES].copy_from_slice(&record.encode());
        let mut j = Journal::new(storage);
        let new = j.commit(state.schedule_trial(Slot::B, 2).unwrap()).unwrap();
        assert_eq!(new.sequence, 0);
        assert_eq!(j.load().unwrap(), Some(new));
        let mut storage = j.into_storage();
        storage.pages[1][14] ^= 0x08;
        let mut j = Journal::new(storage);
        assert_eq!(j.load().unwrap(), Some(record));
        let mut storage = j.into_storage();
        storage.pages[0][15] ^= 0x08;
        assert_eq!(Journal::new(storage).load(), Err(JournalError::Corrupt));
    }
}
