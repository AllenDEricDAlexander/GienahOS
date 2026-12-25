//! Persistent one-attempt trial selection. Only a booted, validated image can confirm itself.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Slot {
    A = 0,
    B = 1,
}

impl Slot {
    pub const fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trial {
    pub slot: Slot,
    pub image_crc: u32,
    pub attempted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootState {
    pub active: Slot,
    pub active_crc: u32,
    pub trial: Option<Trial>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootError {
    InvalidImage,
    InvalidTrial,
    TrialPending,
    WrongSlot,
    NoBootableImage,
    Storage,
    CorruptJournal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootDecision {
    Confirmed(Slot),
    Trial(Slot),
    Rollback(Slot),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootPlan {
    pub decision: BootDecision,
    /// Must be durably saved before jumping to the selected image.
    pub persist: Option<BootState>,
}

impl BootState {
    pub const fn factory(slot: Slot, image_crc: u32) -> Self {
        Self {
            active: slot,
            active_crc: image_crc,
            trial: None,
        }
    }

    pub fn schedule_trial(self, slot: Slot, image_crc: u32) -> Result<Self, BootError> {
        if slot == self.active {
            return Err(BootError::InvalidTrial);
        }
        if self.trial.is_some() {
            return Err(BootError::TrialPending);
        }

        Ok(Self {
            trial: Some(Trial {
                slot,
                image_crc,
                attempted: false,
            }),
            ..self
        })
    }

    /// Pass CRCs only for images whose layout and complete payload have already been verified.
    pub fn prepare_boot(self, validated: [Option<u32>; 2]) -> Result<BootPlan, BootError> {
        let active_is_valid = validated[self.active as usize] == Some(self.active_crc);
        if !active_is_valid {
            return Err(BootError::NoBootableImage);
        }
        if let Some(trial) = self.trial {
            if trial.slot == self.active {
                return Err(BootError::InvalidTrial);
            }
            if !trial.attempted && validated[trial.slot as usize] == Some(trial.image_crc) {
                return Ok(BootPlan {
                    decision: BootDecision::Trial(trial.slot),
                    persist: Some(Self {
                        trial: Some(Trial {
                            attempted: true,
                            ..trial
                        }),
                        ..self
                    }),
                });
            }

            return Ok(BootPlan {
                decision: BootDecision::Rollback(self.active),
                persist: Some(Self {
                    trial: None,
                    ..self
                }),
            });
        }

        Ok(BootPlan {
            decision: BootDecision::Confirmed(self.active),
            persist: None,
        })
    }

    pub fn confirm_boot(self, running_slot: Slot, image_crc: u32) -> Result<Self, BootError> {
        if let Some(trial) = self.trial {
            if trial.slot == running_slot && trial.attempted && trial.image_crc == image_crc {
                return Ok(Self::factory(running_slot, image_crc));
            }
        }

        if running_slot == self.active && image_crc == self.active_crc {
            return Ok(self);
        }

        Err(BootError::WrongSlot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_prevents_rollback() {
        let a = BootState::factory(Slot::A, 11);
        let pending = a.schedule_trial(Slot::B, 22).unwrap();
        let first = pending.prepare_boot([Some(11), Some(22)]).unwrap();
        assert_eq!(first.decision, BootDecision::Trial(Slot::B));
        let attempted = first.persist.unwrap();
        assert_eq!(pending.confirm_boot(Slot::B, 22), Err(BootError::WrongSlot));
        let confirmed = attempted.confirm_boot(Slot::B, 22).unwrap();
        assert_eq!(
            confirmed.prepare_boot([Some(11), Some(22)]).unwrap(),
            BootPlan {
                decision: BootDecision::Confirmed(Slot::B),
                persist: None
            }
        );
    }

    #[test]
    fn unconfirmed_or_corrupt_candidate_rolls_back() {
        let active = BootState::factory(Slot::A, 11);
        let pending = active.schedule_trial(Slot::B, 22).unwrap();
        let first = pending.prepare_boot([Some(11), Some(22)]).unwrap();
        let fail = first
            .persist
            .unwrap()
            .prepare_boot([Some(11), Some(22)])
            .unwrap();
        assert_eq!(fail.decision, BootDecision::Rollback(Slot::A));
        assert_eq!(fail.persist, Some(active));
        let corrupt = pending.prepare_boot([Some(11), Some(23)]).unwrap();
        assert_eq!(corrupt.decision, BootDecision::Rollback(Slot::A));
        assert_eq!(
            active.prepare_boot([None, Some(22)]),
            Err(BootError::NoBootableImage),
        );
    }

    #[test]
    fn wrong_image_cannot_confirm_and_duplicate_requests_rejected() {
        let active = BootState::factory(Slot::A, 11);
        assert_eq!(
            active.schedule_trial(Slot::A, 11),
            Err(BootError::InvalidTrial)
        );
        let pending = active.schedule_trial(Slot::B, 22).unwrap();
        assert_eq!(
            pending.schedule_trial(Slot::B, 24),
            Err(BootError::TrialPending)
        );
        let attempted = pending
            .prepare_boot([Some(11), Some(22)])
            .unwrap()
            .persist
            .unwrap();
        assert_eq!(
            attempted.confirm_boot(Slot::B, 23),
            Err(BootError::WrongSlot)
        );
    }
}
