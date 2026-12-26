mod arch;
mod image;
#[cfg(all(not(feature = "qemu"), feature = "stm32f103ze"))]
mod serial_recovery;
mod storage;
mod watchdog;

pub mod uart;

use gienah_bootloader::{BootDecision, BootError, BootState, Journal, JournalError, Record, Slot};

use arch::current_slot;
use image::image_header;
use storage::{JournalPageError, PageStorage};
use watchdog::{allow_confirmed_watchdog_service, arm_trial_watchdog};

pub use arch::{jump, reset};
#[cfg(all(not(feature = "qemu"), feature = "stm32f103ze"))]
pub use serial_recovery::serial_recovery;
pub use watchdog::service_watchdog;

fn map_journal_error(error: JournalError<JournalPageError>) -> BootError {
    match error {
        JournalError::Storage(_) | JournalError::Verification => BootError::Storage,
        JournalError::Conflict | JournalError::Corrupt => BootError::CorruptJournal,
    }
}

fn journal() -> Journal<PageStorage> {
    Journal::new(PageStorage)
}

fn record(journal: &mut Journal<PageStorage>) -> Result<Record, BootError> {
    journal
        .load()
        .map_err(map_journal_error)?
        .ok_or(BootError::CorruptJournal)
}

pub fn boot_state() -> Result<BootState, BootError> {
    Ok(record(&mut journal())?.state)
}

pub fn choose_boot() -> Result<BootDecision, BootError> {
    #[cfg(feature = "qemu")]
    PageStorage::initialize_retained_pages();

    let validated = [
        image_header(Slot::A).ok().map(|header| header.image_crc),
        image_header(Slot::B).ok().map(|header| header.image_crc),
    ];

    let mut journal = journal();
    let previous = record(&mut journal)?;
    let plan = previous.state.prepare_boot(validated)?;
    if let Some(new_state) = plan.persist {
        journal.commit(new_state).map_err(map_journal_error)?;
    }
    if let BootDecision::Trial(_) = plan.decision {
        arm_trial_watchdog();
    }
    Ok(plan.decision)
}

/// Confirm only the verified image identified by the currently installed vector
/// table. Call after the application's own readiness checks succeed.
pub fn confirm_boot() -> Result<(), BootError> {
    let running = current_slot()?;
    let image = image_header(running)?;
    cortex_m::interrupt::free(|_| {
        let mut journal = journal();
        let previous = record(&mut journal)?;
        let new = previous.state.confirm_boot(running, image.image_crc)?;
        if new != previous.state {
            journal.commit(new).map_err(map_journal_error)?;
            allow_confirmed_watchdog_service();
        }
        Ok(())
    })
}

/// Request a one-attempt trial of a verified image installed in the inactive
/// slot. Physical single-slot configurations reject a secondary slot.
pub fn request_trial(candidate: Slot) -> Result<(), BootError> {
    let running = current_slot()?;
    let running_image = image_header(running)?;
    let candidate_image = image_header(candidate)?;
    cortex_m::interrupt::free(|_| {
        let mut journal = journal();
        let state = record(&mut journal)?.state;
        if running != state.active || running_image.image_crc != state.active_crc {
            return Err(BootError::WrongSlot);
        }
        let pending = state.schedule_trial(candidate, candidate_image.image_crc)?;
        journal.commit(pending).map_err(map_journal_error)?;
        Ok(())
    })
}
