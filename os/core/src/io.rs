//! I/O request options shared by device instances. Cancellation is cooperative:
//! requests cancelled before dispatch do not invoke the driver. Drivers
//! with longer operations may consult the supplied token at safe boundaries.

use core::sync::atomic::{AtomicBool, Ordering};

use gienah_hal::HalError;
use gienah_kernel::Timeout;

use crate::resource::Owner;

pub struct CancellationToken(AtomicBool);

impl CancellationToken {
    pub const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub fn check(&self) -> Result<(), HalError> {
        if self.is_cancelled() {
            Err(HalError::Cancelled)
        } else {
            Ok(())
        }
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy)]
pub struct IoOptions<'a> {
    /// Owner of any exclusive resource required by the operation.
    pub owner: Owner,
    /// Time budget for acquiring the device lock. Driver-specific I/O deadlines
    /// are separate because synchronous hardware operations cannot be interrupted safely.
    pub timeout: Timeout,
    pub cancel: Option<&'a CancellationToken>,
}

impl<'a> IoOptions<'a> {
    pub const fn new(owner: Owner, timeout: Timeout) -> Self {
        Self {
            owner,
            timeout,
            cancel: None,
        }
    }

    pub const fn cancellable(mut self, token: &'a CancellationToken) -> Self {
        self.cancel = Some(token);
        self
    }

    pub fn check_cancel(&self) -> Result<(), HalError> {
        match self.cancel {
            Some(token) => token.check(),
            None => Ok(()),
        }
    }
}
