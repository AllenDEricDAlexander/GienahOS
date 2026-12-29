//! IWDG setup runs before the scheduler, so it cannot wait on SysTick.
use gienah_hal::HalError;

// 40 kHz nominal LSI, prescaler /128. The actual timeout varies with LSI.
const RELOAD_8S: u16 = (40_000u32 * 8 / 128 - 1) as u16;
// 240 ms nominal, 160 ms at an LSI of 60 kHz. The OS watchdog feed
// interval is 100 ms, leaving time for worst-case normal scheduling.
const RELOAD_240MS: u16 = 74;

fn program(
    reload: u16,
    mut write: impl FnMut(u16),
    mut ready: impl FnMut() -> bool,
    mut matches: impl FnMut(u16) -> bool,
) -> Result<(), HalError> {
    // A cold write of PR=5 has been observed to read back as 6 after PVU
    // cleared, doubling the interval. Never accept it without checking.
    for _ in 0..2 {
        write(reload);
        if !(0..30_000).any(|_| ready()) {
            return Err(HalError::Timeout);
        }
        if matches(reload) {
            return Ok(());
        }
    }
    Err(HalError::ProtocolError)
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
impl super::Stm32Iwdg {
    /// Start the independent watchdog with a nominal 8-second timeout.
    /// Once started, it must be serviced even if verification fails.
    pub fn start_8s(iwdg: super::stm32f1xx_hal::pac::IWDG) -> Result<(), HalError> {
        Self::start_with_reload(iwdg, RELOAD_8S)
    }

    /// Short independent watchdog for moving actuators. The actual LSI
    /// frequency varies per MCU. Measure its reset time on the board.
    pub fn start_240ms(iwdg: super::stm32f1xx_hal::pac::IWDG) -> Result<(), HalError> {
        Self::start_with_reload(iwdg, RELOAD_240MS)
    }

    fn start_with_reload(
        iwdg: super::stm32f1xx_hal::pac::IWDG,
        reload: u16,
    ) -> Result<(), HalError> {
        iwdg.kr().write(|w| w.key().start());
        let result = program(
            reload,
            |reload| {
                iwdg.kr().write(|w| w.key().unlock());
                iwdg.pr().write(|w| w.pr().divide_by128());
                iwdg.rlr().write(|w| w.rl().set(reload));
            },
            || iwdg.sr().read().bits() & 3 == 0,
            |reload| {
                iwdg.pr().read().pr().is_divide_by128() && iwdg.rlr().read().rl().bits() == reload
            },
        );
        iwdg.kr().write(|w| w.key().feed());
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    #[test]
    fn waits_for_update_and_retries_a_mismatched_prescaler() {
        let writes = Cell::new(0);
        let polls = Cell::new(0);
        let result = program(
            RELOAD_8S,
            |reload| {
                assert_eq!(reload, 2499);
                writes.set(writes.get() + 1);
                polls.set(0);
            },
            || {
                polls.set(polls.get() + 1);
                polls.get() == 3
            },
            |_| {
                assert_eq!(polls.get(), 3);
                writes.get() == 2
            },
        );
        assert_eq!(result, Ok(()));
        assert_eq!(writes.get(), 2);
    }

    #[test]
    fn short_watchdog_reload_is_distinct() {
        let writes = Cell::new(0);
        let result = program(
            RELOAD_240MS,
            |reload| writes.set(reload),
            || true,
            |reload| writes.get() == reload,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(writes.get(), 74);
    }

    #[test]
    fn stops_on_stuck_update_or_persistent_mismatch() {
        assert_eq!(
            program(RELOAD_8S, |_| {}, || false, |_| panic!("read while busy")),
            Err(HalError::Timeout)
        );
        let mut writes = 0;
        assert_eq!(
            program(RELOAD_8S, |_| writes += 1, || true, |_| false),
            Err(HalError::ProtocolError)
        );
        assert_eq!(writes, 2);
    }
}
