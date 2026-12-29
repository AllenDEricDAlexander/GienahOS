//! Panel FSMC ownership shared by the TFT service and OS application buffers.
use gienah_hal::HalError;
use gienah_os::{
    cell::SyncCell,
    memory::external::{ExternalRam, EXTERNAL_RAM},
};
use gienah_stm32f1_hal::{
    sram::{self, WORDS},
    stm32f1xx_hal::pac::FSMC,
    GpioPort, Stm32GpioPin,
};

static FSMC_BUS: SyncCell<Option<FSMC>> = SyncCell::new(None);
static STATUS: SyncCell<Result<(), HalError>> = SyncCell::new(Err(HalError::NotAttached));

pub(super) fn with_fsmc<R>(
    operation: impl FnOnce(&mut FSMC) -> Result<R, HalError>,
) -> Result<R, HalError> {
    FSMC_BUS
        .try_with(|slot| operation(slot.as_mut().ok_or(HalError::NotAttached)?))
        .unwrap_or(Err(HalError::Busy))
}

struct PanelRam;
impl ExternalRam for PanelRam {
    fn words(&self) -> usize {
        WORDS
    }

    fn with_words(
        &mut self,
        offset: usize,
        count: usize,
        access: &mut dyn FnMut(&mut [u16]),
    ) -> Result<(), HalError> {
        with_fsmc(|fsmc| {
            // SAFETY: the pool gives each buffer a disjoint range and
            // serializes the memory callback. The board bus lease excludes
            // all concurrent NE4 transactions.
            unsafe { sram::with_sram_ne3(fsmc, offset, count, access) }
        })
    }
}

/// Transfer FSMC ownership to the shared bus regardless of SRAM availability.
/// A failed SRAM probe must leave the TFT service usable.
pub(super) fn init(fsmc: FSMC) {
    FSMC_BUS
        .try_with(|slot| *slot = Some(fsmc))
        .expect("FSMC boot owner");
    let result = with_fsmc(|fsmc| {
        GpioPort::G.require_clock()?;
        let _lcd_cs = Stm32GpioPin::into_push_pull_output(GpioPort::G, 12, true);
        // SAFETY: no application allocation or TFT access exists yet,
        // and the shell GPIO map reserves the entire shared bus.
        unsafe { sram::initialize_sram_ne3(fsmc) }
    })
    .and_then(|()| {
        let driver = cortex_m::singleton!(: PanelRam = PanelRam).ok_or(HalError::Busy)?;
        EXTERNAL_RAM.attach(driver)
    });
    STATUS
        .try_with(|status| *status = result)
        .expect("FSMC boot status");
}

pub(super) fn status() -> Result<(), HalError> {
    STATUS
        .try_with(|status| *status)
        .unwrap_or(Err(HalError::Busy))
}

pub(super) fn command(args: &str, out: &mut dyn core::fmt::Write) {
    if let Err(error) = status() {
        let _ = writeln!(out, "FSMC NE3 SRAM offline: {:?}", error);
        return;
    }
    let result = match args {
        "" => Ok(()),
        "check" => {
            // Verify one managed scratch allocation without touching any
            // live application's buffers (including the display tile).
            (|| {
                let mut scratch = EXTERNAL_RAM.allocate(64)?;
                let pattern = core::array::from_fn::<_, 64, _>(|i| 0x55aa ^ i as u16);
                scratch.write(0, &pattern)?;
                let mut observed = [0; 64];
                scratch.read(0, &mut observed)?;
                if pattern != observed {
                    return Err(HalError::ProtocolError);
                }
                scratch.write(0, &pattern.map(|word| !word))?;
                scratch.read(0, &mut observed)?;
                if pattern.map(|word| !word) != observed {
                    return Err(HalError::ProtocolError);
                }
                Ok(())
            })()
        }
        _ => {
            let _ = writeln!(out, "Usage: board sram [check]");
            return;
        }
    };
    if let Err(error) = result {
        let _ = writeln!(out, "FSMC NE3 SRAM check failed: {:?}", error);
        return;
    }
    if args == "check" {
        let _ = writeln!(out, "FSMC NE3 SRAM check PASS (managed scratch)");
    }
    if let Some(stats) = EXTERNAL_RAM.stats() {
        let _ = writeln!(
            out,
            "FSMC NE3 SRAM total={} used={} free={} largest={} active={} peak={} failed={}",
            stats.total_bytes,
            stats.used_bytes,
            stats.total_bytes - stats.used_bytes,
            stats.largest_free_bytes,
            stats.active_allocations,
            stats.peak_used_bytes,
            stats.failed_allocations,
        );
    }
}
