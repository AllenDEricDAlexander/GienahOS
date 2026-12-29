//! RCC_CSR reset policy, shared with the virtual board. Read before
//! clearing RMVF. PINRSTF accompanies power-on resets, manual NRST button
//! presses, and brief power-switch toggles before rail capacitors discharge.
use gienah_balance::Controller;

pub(crate) const POWER_ON: u32 = 1 << 27;
pub(crate) const PIN: u32 = 1 << 26;
const SOFTWARE: u32 = 1 << 28;
const IWDG: u32 = 1 << 29;
const WWDG: u32 = 1 << 30;
const LOW_POWER: u32 = 1 << 31;

#[derive(Clone, Copy)]
pub(crate) struct Reset(pub(crate) u32);

impl Reset {
    pub(crate) fn cold(self) -> bool {
        const FAULTS: u32 = SOFTWARE | IWDG | WWDG | LOW_POWER;
        self.0 & FAULTS == 0 && self.0 & (POWER_ON | PIN) != 0
    }

    #[allow(dead_code)]
    pub(crate) fn controller(self, bias_written: bool) -> Controller {
        Controller::direct_boot(bias_written, self.cold())
    }

    #[cfg(not(feature = "qemu"))]
    pub(crate) fn label(self) -> &'static str {
        for (mask, label) in [
            (IWDG, "IWDG"),
            (WWDG, "WWDG"),
            (SOFTWARE, "software"),
            (LOW_POWER, "low-power"),
            (POWER_ON, "power-on"),
            (PIN, "NRST"),
        ] {
            if self.0 & mask != 0 {
                return label;
            }
        }
        "unknown"
    }
}
