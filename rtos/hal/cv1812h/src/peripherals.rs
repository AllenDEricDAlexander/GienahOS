//! CV1812H & QEMU `virt` Clock, Watchdog (`DW_apb_wdt`), 4-ch PWM, 12-bit SARADC, and M-mode PLIC.

#[cfg(target_arch = "riscv64")]
use core::ptr;

use gienah_hal::{AdcController, ClockInfo, HalError, PwmController, Watchdog};

use crate::memmap::{
    CLINT_BASE, PLIC_BASE, PWM0_BASE, QEMU_CLINT_BASE, QEMU_PLIC_BASE, SARADC_BASE, WDT1_BASE,
};

#[cfg(target_arch = "riscv64")]
#[inline]
fn mmio_read32(addr: usize) -> u32 {
    // SAFETY: Caller passes a 4-byte aligned peripheral MMIO register address valid on target.
    unsafe { ptr::read_volatile(addr as *const u32) }
}

#[cfg(target_arch = "riscv64")]
#[inline]
fn mmio_write32(addr: usize, val: u32) {
    // SAFETY: Caller passes a 4-byte aligned peripheral MMIO register address valid on target.
    unsafe {
        ptr::write_volatile(addr as *mut u32, val);
    }
}

// ============================================================================
// ClockInfo (`Cv1812hClock`)
// ============================================================================

/// Platform clock tree & interrupt controller topology descriptor for `C906L` and QEMU `virt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cv1812hClock {
    pub sysclk_hz: u32,
    pub apb_hz: u32,
    pub mtime_hz: u32,
    pub clint_base: usize,
    pub plic_base: usize,
    pub has_mmio_mtime: bool,
}

impl Cv1812hClock {
    /// Sophgo CV1812H `C906L` (`C906_2ND`) nominal profile:
    /// 700 MHz CPU, 25 MHz APB/UART & `rdtime` counter, T-Head CLINT (`rdtime` CSR, no MMIO `mtime`).
    pub const C906L_700MHZ: Self = Self {
        sysclk_hz: 700_000_000,
        apb_hz: 25_000_000,
        mtime_hz: 25_000_000,
        clint_base: CLINT_BASE,
        plic_base: PLIC_BASE,
        has_mmio_mtime: false,
    };

    /// QEMU `riscv64` `-machine virt` profile:
    /// 10 MHz timebase/bus with standard SiFive CLINT MMIO `mtime` (`+0xBFF8`) and PLIC.
    pub const QEMU_VIRT: Self = Self {
        sysclk_hz: 10_000_000,
        apb_hz: 10_000_000,
        mtime_hz: 10_000_000,
        clint_base: QEMU_CLINT_BASE,
        plic_base: QEMU_PLIC_BASE,
        has_mmio_mtime: true,
    };
}

impl ClockInfo for Cv1812hClock {
    #[inline]
    fn cpu_hz(&self) -> u32 {
        self.sysclk_hz
    }

    #[inline]
    fn bus_hz(&self) -> u32 {
        self.apb_hz
    }
}

// ============================================================================
// DesignWare `DW_apb_wdt` Watchdog (`Cv1812hWatchdog`)
// ============================================================================

/// `DW_apb_wdt` Control Register offset (`WDT_EN` bit 0, `RMOD` bit 1).
pub const WDOG_CR_OFFSET: usize = 0x00;
/// `DW_apb_wdt` Timeout Range Register offset (`TOP` bits `[3:0]`, `TOP_INIT` bits `[7:4]`).
pub const WDOG_TORR_OFFSET: usize = 0x04;
/// `DW_apb_wdt` Counter Restart Register offset.
pub const WDOG_CRR_OFFSET: usize = 0x0C;
/// `DW_apb_wdt` restart magic byte (`0x76`).
pub const WDOG_CRR_KICK_MAGIC: u32 = 0x76;

/// DesignWare `DW_apb_wdt` watchdog driver (defaults to `WDT1_BASE` so Linux retains `WDT0`).
///
/// In `qemu` or non-`riscv64` host mode, maintains a deterministic shadow kick counter without
/// touching unmapped MMIO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cv1812hWatchdog {
    base: usize,
    feeds: u32,
    enabled: bool,
}

impl Default for Cv1812hWatchdog {
    fn default() -> Self {
        Self::new_wdt1()
    }
}

impl Cv1812hWatchdog {
    /// Construct a watchdog handle for a specific `DW_apb_wdt` base address.
    #[inline]
    pub const fn new(base: usize) -> Self {
        Self {
            base,
            feeds: 0,
            enabled: false,
        }
    }

    /// Construct a watchdog handle targeting `WDT1_BASE` (`0x0301_1000`, dedicated to `C906L`).
    #[inline]
    pub const fn new_wdt1() -> Self {
        Self::new(WDT1_BASE)
    }

    /// Physical MMIO base address of this watchdog block.
    #[inline]
    pub const fn base(&self) -> usize {
        self.base
    }

    /// Number of [`Watchdog::feed`] invocations observed on this handle.
    #[inline]
    pub const fn feed_count(&self) -> u32 {
        self.feeds
    }

    /// Whether [`Cv1812hWatchdog::start`] has been called.
    #[inline]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Program timeout range `top` (`0..=15`) and enable `DW_apb_wdt` in system-reset mode.
    pub fn start(&mut self, top: u8) {
        let nibble = u32::from(top & 0x0F);
        let torr = nibble | (nibble << 4);
        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        {
            mmio_write32(self.base + WDOG_TORR_OFFSET, torr);
            mmio_write32(self.base + WDOG_CRR_OFFSET, WDOG_CRR_KICK_MAGIC);
            // Bit 0 = WDT_EN, Bit 1 = RMOD (0 = generate system reset directly on timeout).
            mmio_write32(self.base + WDOG_CR_OFFSET, 0x01);
        }
        #[cfg(any(feature = "qemu", not(target_arch = "riscv64")))]
        let _ = torr;

        self.enabled = true;
    }
}

impl Watchdog for Cv1812hWatchdog {
    #[inline]
    fn feed(&mut self) {
        self.feeds = self.feeds.wrapping_add(1);
        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        {
            mmio_write32(self.base + WDOG_CRR_OFFSET, WDOG_CRR_KICK_MAGIC);
        }
    }
}

// ============================================================================
// 4-Channel Hardware PWM (`Cv1812hPwm`)
// ============================================================================

/// Number of channels per CV1812H PWM controller block (`0..4`).
pub const PWM_CHANNELS: usize = 4;
/// Default CV1812H PWM reference input clock (`100 MHz`).
pub const PWM_DEFAULT_CLK_HZ: u32 = 100_000_000;

/// `HLPERIODn` register offset (`ch * 8 + 0x00`).
pub const fn pwm_hlperiod_offset(ch: usize) -> usize {
    ch * 8
}
/// `PERIODn` register offset (`ch * 8 + 0x04`).
pub const fn pwm_period_offset(ch: usize) -> usize {
    ch * 8 + 0x04
}
/// Polarity / mode register offset (`POLARITY` bits `[3:0]`).
pub const PWM_POLARITY_OFFSET: usize = 0x40;
/// Start enable register offset (`PWMSTART` bits `[3:0]`).
pub const PWM_START_OFFSET: usize = 0x44;
/// Dynamic period reload trigger register offset (`PWMUPDATE` bits `[3:0]`).
pub const PWM_UPDATE_OFFSET: usize = 0x4C;
/// Output pad driver enable register offset (`PWM_OE` bits `[3:0]`).
pub const PWM_OE_OFFSET: usize = 0xD0;

/// CV1812H 4-channel (`0..4`) hardware PWM controller with deterministic shadow state.
#[derive(Debug, Clone)]
pub struct Cv1812hPwm {
    base: usize,
    clk_hz: u32,
    active: [Option<(u32, u16)>; PWM_CHANNELS],
    pin_map: [Option<u8>; PWM_CHANNELS],
}

impl Default for Cv1812hPwm {
    fn default() -> Self {
        Self::new_pwm0()
    }
}

impl Cv1812hPwm {
    /// Construct a 4-channel PWM controller at `base` clocked at `clk_hz`.
    #[inline]
    pub const fn new(base: usize, clk_hz: u32) -> Self {
        Self {
            base,
            clk_hz: if clk_hz == 0 {
                PWM_DEFAULT_CLK_HZ
            } else {
                clk_hz
            },
            active: [None; PWM_CHANNELS],
            pin_map: [None; PWM_CHANNELS],
        }
    }

    /// Construct the primary `PWM0` block (`0x0306_0000`, `100 MHz` clock).
    #[inline]
    pub const fn new_pwm0() -> Self {
        Self::new(PWM0_BASE, PWM_DEFAULT_CLK_HZ)
    }

    /// Attach optional virtual GPIO numbers for pin-lease tracking in `gienah_os::device`.
    #[inline]
    pub const fn with_pin_map(mut self, pin_map: [Option<u8>; PWM_CHANNELS]) -> Self {
        self.pin_map = pin_map;
        self
    }

    /// Physical MMIO base address of this PWM block.
    #[inline]
    pub const fn base(&self) -> usize {
        self.base
    }

    /// PWM source clock frequency in Hz.
    #[inline]
    pub const fn clk_hz(&self) -> u32 {
        self.clk_hz
    }

    /// Compute 30-bit `(period_ticks, high_ticks)` for `(freq_hz, duty_permille)`.
    #[inline]
    pub const fn compute_periods(&self, freq_hz: u32, duty_permille: u16) -> (u32, u32) {
        let raw_period = (self.clk_hz as u64) / (freq_hz as u64);
        let period = if raw_period < 2 {
            2
        } else if raw_period > 0x3FFF_FFFF {
            0x3FFF_FFFF
        } else {
            raw_period as u32
        };
        let high = (((period as u64) * (duty_permille as u64) + 500) / 1_000) as u32;
        let clamped_high = if high > period { period } else { high };
        (period, clamped_high)
    }
}

impl PwmController for Cv1812hPwm {
    #[inline]
    fn max_channel(&self) -> u8 {
        (PWM_CHANNELS - 1) as u8
    }

    #[inline]
    fn gpio_pin(&self, channel: u8) -> Option<u8> {
        if (channel as usize) < PWM_CHANNELS {
            self.pin_map[channel as usize]
        } else {
            None
        }
    }

    fn set_pwm(&mut self, channel: u8, freq_hz: u32, duty_permille: u16) -> Result<(), HalError> {
        let ch = channel as usize;
        if ch >= PWM_CHANNELS || freq_hz == 0 || duty_permille > 1_000 {
            return Err(HalError::InvalidChannel);
        }

        let (period_ticks, high_ticks) = self.compute_periods(freq_hz, duty_permille);
        let low_ticks = period_ticks - high_ticks;

        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        {
            let bit = 1u32 << ch;
            // Active-high polarity (POLARITY[ch] = 0): output is low for `HLPERIOD` cycles
            // and high for `PERIOD - HLPERIOD` (`high_ticks`) cycles.
            let pol = mmio_read32(self.base + PWM_POLARITY_OFFSET) & !bit;
            mmio_write32(self.base + PWM_POLARITY_OFFSET, pol);
            mmio_write32(self.base + pwm_hlperiod_offset(ch), low_ticks);
            mmio_write32(self.base + pwm_period_offset(ch), period_ticks);
            mmio_write32(
                self.base + PWM_OE_OFFSET,
                mmio_read32(self.base + PWM_OE_OFFSET) | bit,
            );

            let started = mmio_read32(self.base + PWM_START_OFFSET);
            if (started & bit) != 0 {
                mmio_write32(self.base + PWM_UPDATE_OFFSET, bit);
            } else {
                mmio_write32(self.base + PWM_START_OFFSET, started | bit);
            }
        }
        #[cfg(any(feature = "qemu", not(target_arch = "riscv64")))]
        let _ = low_ticks;

        self.active[ch] = Some((freq_hz, duty_permille));
        Ok(())
    }

    fn disable_pwm(&mut self, channel: u8) -> Result<(), HalError> {
        let ch = channel as usize;
        if ch >= PWM_CHANNELS {
            return Err(HalError::InvalidChannel);
        }

        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        {
            let bit = 1u32 << ch;
            mmio_write32(
                self.base + PWM_START_OFFSET,
                mmio_read32(self.base + PWM_START_OFFSET) & !bit,
            );
            mmio_write32(
                self.base + PWM_OE_OFFSET,
                mmio_read32(self.base + PWM_OE_OFFSET) & !bit,
            );
        }

        self.active[ch] = None;
        Ok(())
    }

    fn get_pwm(&self, channel: u8) -> Result<Option<(u32, u16)>, HalError> {
        let ch = channel as usize;
        if ch >= PWM_CHANNELS {
            return Err(HalError::InvalidChannel);
        }
        Ok(self.active[ch])
    }
}

// ============================================================================
// 12-Bit SAR ADC (`Cv1812hSarAdc`)
// ============================================================================

/// Number of CV1812H SARADC channels (`0..4`).
pub const SARADC_CHANNELS: usize = 4;
/// Nominal CV1812H SARADC full-scale reference voltage (`3300 mV`).
pub const SARADC_VREF_MV: u32 = 3_300;
/// Maximum 12-bit raw ADC code (`4095`).
pub const SARADC_MAX_RAW: u16 = 4_095;

/// `SARADC_CTRL` register offset (`bit 0` = enable, `bits [7:4]` = channel select).
pub const SARADC_CTRL_OFFSET: usize = 0x04;
/// `SARADC_STATUS` register offset (`bit 0` = busy).
pub const SARADC_STATUS_OFFSET: usize = 0x08;
/// `SARADC_CYC_SET` register offset (startup / sample / capture timing).
pub const SARADC_CYC_SET_OFFSET: usize = 0x0C;
/// `SARADC_CH_RESULT` base offset (`0x14 + ch * 4`, `bits [11:0]` = 12-bit sample).
pub const SARADC_RESULT_BASE_OFFSET: usize = 0x14;

#[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
const SARADC_DEFAULT_CYC_SET: u32 = 0x000F_1F0F;
#[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
const SARADC_POLL_LIMIT: u32 = 20_000;

/// CV1812H 12-bit (`3300 mV` reference, channels `0..4`) SAR ADC controller.
#[derive(Debug, Clone)]
pub struct Cv1812hSarAdc {
    base: usize,
    sim_raw: [u16; SARADC_CHANNELS],
}

impl Default for Cv1812hSarAdc {
    fn default() -> Self {
        Self::new()
    }
}

impl Cv1812hSarAdc {
    /// Construct a SAR ADC controller at [`SARADC_BASE`] (`0x030F_0000`).
    #[inline]
    pub const fn new() -> Self {
        Self::with_base(SARADC_BASE)
    }

    /// Construct a SAR ADC controller with a custom MMIO base address.
    #[inline]
    pub const fn with_base(base: usize) -> Self {
        Self {
            base,
            sim_raw: [2048, 1024, 3072, 4095],
        }
    }

    /// Physical MMIO base address of this SARADC block.
    #[inline]
    pub const fn base(&self) -> usize {
        self.base
    }

    /// Convert a 12-bit raw sample (`0..=4095`) into millivolts (`0..=3300 mV`).
    #[inline]
    pub const fn raw_to_millivolts(raw: u16) -> u16 {
        let clamped = if raw > SARADC_MAX_RAW {
            SARADC_MAX_RAW
        } else {
            raw
        };
        (((clamped as u32) * SARADC_VREF_MV) / (SARADC_MAX_RAW as u32)) as u16
    }

    /// Read current simulated 12-bit channel values (`0..4`).
    #[inline]
    pub const fn simulated_samples(&self) -> [u16; SARADC_CHANNELS] {
        self.sim_raw
    }

    /// Override simulated 12-bit raw count for `channel` (`0..4`) in QEMU / host tests.
    pub fn set_simulated_raw(&mut self, channel: u8, raw_12bit: u16) -> Result<(), HalError> {
        let ch = channel as usize;
        if ch >= SARADC_CHANNELS {
            return Err(HalError::InvalidChannel);
        }
        self.sim_raw[ch] = raw_12bit & SARADC_MAX_RAW;
        Ok(())
    }
}

impl AdcController for Cv1812hSarAdc {
    #[inline]
    fn resolution_bits(&self) -> u8 {
        12
    }

    fn read_raw(&mut self, channel: u8) -> Result<u16, HalError> {
        let ch = channel as usize;
        if ch >= SARADC_CHANNELS {
            return Err(HalError::InvalidChannel);
        }

        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        {
            if mmio_read32(self.base + SARADC_CYC_SET_OFFSET) == 0 {
                mmio_write32(self.base + SARADC_CYC_SET_OFFSET, SARADC_DEFAULT_CYC_SET);
            }
            let ctrl = (1u32 << (4 + ch)) | 1u32;
            mmio_write32(self.base + SARADC_CTRL_OFFSET, ctrl);

            let mut guard = SARADC_POLL_LIMIT;
            while (mmio_read32(self.base + SARADC_STATUS_OFFSET) & 0x01) != 0 {
                if guard == 0 {
                    return Err(HalError::Timeout);
                }
                guard -= 1;
                core::hint::spin_loop();
            }

            let res_addr = self.base + SARADC_RESULT_BASE_OFFSET + ch * 4;
            Ok((mmio_read32(res_addr) & u32::from(SARADC_MAX_RAW)) as u16)
        }

        #[cfg(any(feature = "qemu", not(target_arch = "riscv64")))]
        {
            Ok(self.sim_raw[ch] & SARADC_MAX_RAW)
        }
    }

    #[inline]
    fn read_millivolts(&mut self, channel: u8) -> Result<u16, HalError> {
        self.read_sample(channel).map(|(_, mv)| mv)
    }

    #[inline]
    fn read_sample(&mut self, channel: u8) -> Result<(u16, u16), HalError> {
        let raw = self.read_raw(channel)?;
        Ok((raw, Self::raw_to_millivolts(raw)))
    }
}

// ============================================================================
// RISC-V M-Mode Platform-Level Interrupt Controller (`Cv1812hPlic`)
// ============================================================================

/// Maximum IRQ ID accepted by standard RISC-V PLIC (`1..=1023`).
pub const PLIC_MAX_IRQ: u32 = 1023;
const PLIC_ENABLE_BASE_OFFSET: usize = 0x2000;
const PLIC_ENABLE_CONTEXT_STRIDE: usize = 0x80;
const PLIC_CONTEXT_BASE_OFFSET: usize = 0x20_0000;
const PLIC_CONTEXT_STRIDE: usize = 0x1000;
const PLIC_THRESHOLD_OFFSET: usize = 0x00;
const PLIC_CLAIM_COMPLETE_OFFSET: usize = 0x04;
/// Number of 32-IRQ enable words cleared on [`Cv1812hPlic::init_hart`] (128 IRQs, safe on both CV1812H and QEMU `virt`).
const PLIC_INIT_ENABLE_WORDS: usize = 4;

/// M-mode RISC-V PLIC helper for XuanTie `C906L` (`0x7000_0000`) and QEMU `virt` (`0x0C00_0000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cv1812hPlic {
    base: usize,
}

impl Cv1812hPlic {
    /// Construct an M-mode PLIC helper for `base`.
    #[inline]
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    /// Construct an M-mode PLIC helper for CV1812H (`PLIC_BASE = 0x7000_0000`).
    #[inline]
    pub const fn new_cv1812h() -> Self {
        Self::new(PLIC_BASE)
    }

    /// Construct an M-mode PLIC helper for QEMU `virt` (`QEMU_PLIC_BASE = 0x0C00_0000`).
    #[inline]
    pub const fn new_qemu() -> Self {
        Self::new(QEMU_PLIC_BASE)
    }

    /// Physical MMIO base address of this PLIC.
    #[inline]
    pub const fn base(&self) -> usize {
        self.base
    }

    /// Map `hart` ID to its M-mode PLIC context index (`2 * hart`).
    #[inline]
    pub const fn m_context(hart: usize) -> usize {
        hart * 2
    }

    /// Compute priority register address for `irq` (`1..=1023`).
    #[inline]
    pub const fn priority_addr(&self, irq: u32) -> usize {
        self.base + (irq as usize) * 4
    }

    /// Compute M-mode enable word address for `(hart, irq)`.
    #[inline]
    pub const fn enable_word_addr(&self, hart: usize, irq: u32) -> usize {
        let ctx = Self::m_context(hart);
        self.base
            + PLIC_ENABLE_BASE_OFFSET
            + ctx * PLIC_ENABLE_CONTEXT_STRIDE
            + ((irq as usize) / 32) * 4
    }

    /// Compute M-mode priority threshold register address for `hart`.
    #[inline]
    pub const fn threshold_addr(&self, hart: usize) -> usize {
        let ctx = Self::m_context(hart);
        self.base + PLIC_CONTEXT_BASE_OFFSET + ctx * PLIC_CONTEXT_STRIDE + PLIC_THRESHOLD_OFFSET
    }

    /// Compute M-mode claim/complete register address for `hart`.
    #[inline]
    pub const fn claim_addr(&self, hart: usize) -> usize {
        let ctx = Self::m_context(hart);
        self.base
            + PLIC_CONTEXT_BASE_OFFSET
            + ctx * PLIC_CONTEXT_STRIDE
            + PLIC_CLAIM_COMPLETE_OFFSET
    }

    /// Clear M-mode interrupt enables (first 128 sources) and set priority threshold to `0` on `hart`.
    pub fn init_hart(&self, hart: usize) {
        #[cfg(target_arch = "riscv64")]
        {
            let ctx = Self::m_context(hart);
            let en_base = self.base + PLIC_ENABLE_BASE_OFFSET + ctx * PLIC_ENABLE_CONTEXT_STRIDE;
            let mut word = 0usize;
            while word < PLIC_INIT_ENABLE_WORDS {
                mmio_write32(en_base + word * 4, 0);
                word += 1;
            }
            mmio_write32(self.threshold_addr(hart), 0);
        }
        #[cfg(not(target_arch = "riscv64"))]
        let _ = (hart, PLIC_INIT_ENABLE_WORDS, self.threshold_addr(hart));
    }

    /// Configure `irq` priority (`>= 1`) and unmask it for `hart` M-mode context.
    pub fn enable(&self, hart: usize, irq: u32, priority: u32) {
        if irq == 0 || irq > PLIC_MAX_IRQ {
            return;
        }
        #[cfg(target_arch = "riscv64")]
        {
            let prio = if priority == 0 { 1 } else { priority };
            mmio_write32(self.priority_addr(irq), prio);
            let en_addr = self.enable_word_addr(hart, irq);
            let mask = 1u32 << (irq % 32);
            mmio_write32(en_addr, mmio_read32(en_addr) | mask);
        }
        #[cfg(not(target_arch = "riscv64"))]
        let _ = (
            priority,
            self.priority_addr(irq),
            self.enable_word_addr(hart, irq),
        );
    }

    /// Mask `irq` for `hart` M-mode context.
    pub fn disable(&self, hart: usize, irq: u32) {
        if irq == 0 || irq > PLIC_MAX_IRQ {
            return;
        }
        #[cfg(target_arch = "riscv64")]
        {
            let en_addr = self.enable_word_addr(hart, irq);
            let mask = 1u32 << (irq % 32);
            mmio_write32(en_addr, mmio_read32(en_addr) & !mask);
        }
        #[cfg(not(target_arch = "riscv64"))]
        let _ = self.enable_word_addr(hart, irq);
    }

    /// Claim highest-priority pending interrupt for `hart` M-mode context (`0` if none).
    #[inline]
    pub fn claim(&self, hart: usize) -> u32 {
        #[cfg(target_arch = "riscv64")]
        {
            mmio_read32(self.claim_addr(hart))
        }
        #[cfg(not(target_arch = "riscv64"))]
        {
            let _ = self.claim_addr(hart);
            0
        }
    }

    /// Signal completion of claimed `irq` to `hart` M-mode context.
    #[inline]
    pub fn complete(&self, hart: usize, irq: u32) {
        if irq == 0 || irq > PLIC_MAX_IRQ {
            return;
        }
        #[cfg(target_arch = "riscv64")]
        {
            mmio_write32(self.claim_addr(hart), irq);
        }
        #[cfg(not(target_arch = "riscv64"))]
        let _ = self.claim_addr(hart);
    }
}
