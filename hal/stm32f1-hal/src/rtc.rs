//! STM32F1 RTC (RM0008). Progress oscillator startup and APB
//! synchronization without blocking the caller or resetting the backup
//! domain. The RTC counter is a 32-bit value; calendar policy is external.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Starting,
    Lse,
    Lsi,
    HseDiv128,
    Unavailable,
}

#[cfg(any(test, all(target_arch = "arm", not(feature = "qemu"))))]
mod implementation {
    use super::Source;
    use gienah_hal::HalError;
    const LSEON: u32 = 1;
    const LSERDY: u32 = 1 << 1;
    const RTCSEL: u32 = 3 << 8;
    const RTCEN: u32 = 1 << 15;
    const BDRST: u32 = 1 << 16;
    const RSF: u32 = 1 << 3;
    const CNF: u32 = 1 << 4;
    const RTOFF: u32 = 1 << 5;
    // The three event flags are clear-on-zero. Writing ones leaves them alone.
    const EVENT_FLAGS: u32 = 7;
    const LSE_TIMEOUT_MS: u32 = 5_000;
    const RETRY_MS: u32 = 1_000;

    // RM0008 §18.3.4. Clearing CNF starts the asynchronous update. The
    // backup domain must remain writable until RTOFF returns, including
    // for a prescaler update. Poll outside any IRQ-masked region.
    fn finish_write(mut crl: impl FnMut() -> u32) -> Result<(), HalError> {
        for _ in 0..16_384 {
            if crl() & (RTOFF | CNF) == RTOFF {
                return Ok(());
            }
        }
        Err(HalError::Timeout)
    }
    const OTHER_CLOCK_TIMEOUT_MS: u32 = 250;
    const SYNC_TIMEOUT_MS: u32 = 250;

    fn selected(bdcr: u32) -> Option<Source> {
        match (bdcr & RTCSEL) >> 8 {
            1 => Some(Source::Lse),
            2 => Some(Source::Lsi),
            3 => Some(Source::HseDiv128),
            _ => None,
        }
    }

    fn bits(source: Source) -> u32 {
        match source {
            Source::Lse => 1 << 8,
            Source::Lsi => 2 << 8,
            Source::HseDiv128 => 3 << 8,
            _ => 0,
        }
    }

    trait Io {
        fn enable_access(&mut self) -> Result<(), HalError>;
        fn bdcr(&self) -> u32;
        /// Set requested bits without resetting the domain or clearing any
        /// existing oscillator selection.
        fn set_bdcr(&mut self, bits: u32) -> Result<(), HalError>;
        fn start_lsi(&mut self);
        fn lsi_ready(&self) -> bool;
        fn hse_ready(&self) -> bool;
        fn crl(&self) -> u32;
        fn clear_sync(&mut self) -> Result<(), HalError>;
        fn set_prescaler(&mut self, divider: u32) -> Result<(), HalError>;
        fn counter(&self) -> Result<u32, HalError>;
        fn set_counter(&mut self, seconds: u32) -> Result<(), HalError>;
    }

    #[derive(Clone, Copy)]
    enum Phase {
        Start,
        Waiting {
            source: Source,
            fresh: bool,
            since: u32,
        },
        Syncing {
            source: Source,
            fresh: bool,
            cleared: bool,
            since: u32,
        },
        Prescaler {
            source: Source,
            since: u32,
        },
        Ready(Source),
        Failed {
            since: u32,
            error: HalError,
        },
    }

    struct Driver<R: Io> {
        io: R,
        phase: Phase,
        // Only finish a divider we selected ourselves during this boot.
        // The divider of a previously running RTC remains untouched.
        pending_divider: Option<Source>,
    }

    impl<R: Io> Driver<R> {
        const fn new(io: R) -> Self {
            Self {
                io,
                phase: Phase::Start,
                pending_divider: None,
            }
        }

        fn running(&self, source: Source) -> bool {
            match source {
                Source::Lse => self.io.bdcr() & LSERDY != 0,
                Source::Lsi => self.io.lsi_ready(),
                Source::HseDiv128 => self.io.hse_ready(),
                _ => false,
            }
        }

        fn start_clock(
            &mut self,
            source: Source,
            fresh: bool,
            now: u32,
        ) -> Result<Phase, HalError> {
            match source {
                Source::Lse => self.io.set_bdcr(LSEON)?,
                Source::Lsi => self.io.start_lsi(),
                // HSE also supplies the system clock; do not change its state.
                Source::HseDiv128 => {}
                _ => return Err(HalError::Unsupported),
            }
            Ok(Phase::Waiting {
                source,
                fresh,
                since: now,
            })
        }

        fn step(&mut self, now: u32) -> Result<Phase, HalError> {
            let next = match self.phase {
                Phase::Start => {
                    self.io.enable_access()?;
                    let existing = selected(self.io.bdcr());
                    return self.start_clock(
                        existing.unwrap_or(Source::Lse),
                        existing.is_none(),
                        now,
                    );
                }
                Phase::Waiting {
                    source,
                    fresh,
                    since,
                } => {
                    if self.running(source) {
                        // RTCSEL can be selected only once per backup domain.
                        // Never reset the domain to switch an existing choice.
                        let fresh = match selected(self.io.bdcr()) {
                            None if fresh => {
                                self.io.set_bdcr(bits(source) | RTCEN)?;
                                self.pending_divider = Some(source);
                                true
                            }
                            Some(existing) if existing == source => {
                                self.io.set_bdcr(RTCEN)?;
                                self.pending_divider == Some(source)
                            }
                            _ => return Err(HalError::ProtocolError),
                        };
                        let bdcr = self.io.bdcr();
                        if selected(bdcr) != Some(source) || bdcr & RTCEN == 0 {
                            return Err(HalError::ProtocolError);
                        }
                        // An earlier owner may still have a write pending.
                        // RTC_CRL itself is write-protected while RTOFF=0.
                        let cleared = self.io.crl() & (RTOFF | CNF) == RTOFF;
                        if cleared {
                            self.io.clear_sync()?;
                        }
                        Phase::Syncing {
                            source,
                            fresh,
                            cleared,
                            since: now,
                        }
                    } else {
                        let timeout = if source == Source::Lse {
                            LSE_TIMEOUT_MS
                        } else {
                            OTHER_CLOCK_TIMEOUT_MS
                        };
                        if now.wrapping_sub(since) < timeout {
                            self.phase
                        } else if fresh && source == Source::Lse {
                            return self.start_clock(Source::Lsi, true, now);
                        } else {
                            return Err(HalError::Timeout);
                        }
                    }
                }
                Phase::Syncing {
                    source,
                    fresh,
                    cleared,
                    since,
                } => {
                    if !cleared && self.io.crl() & (RTOFF | CNF) == RTOFF {
                        self.io.clear_sync()?;
                        Phase::Syncing {
                            source,
                            fresh,
                            cleared: true,
                            since: now,
                        }
                    } else if cleared && self.io.crl() & (RSF | RTOFF | CNF) == RSF | RTOFF {
                        if fresh {
                            // 32.768 kHz LSE or nominal 40 kHz LSI. Existing
                            // dividers are preserved as PRL is write-only.
                            let divider = match source {
                                Source::Lse => 32_768 - 1,
                                Source::Lsi => 40_000 - 1,
                                _ => return Err(HalError::ProtocolError),
                            };
                            self.io.set_prescaler(divider)?;
                            Phase::Prescaler { source, since: now }
                        } else {
                            Phase::Ready(source)
                        }
                    } else if now.wrapping_sub(since) >= SYNC_TIMEOUT_MS {
                        return Err(HalError::Timeout);
                    } else {
                        self.phase
                    }
                }
                Phase::Prescaler { source, since } => {
                    if self.io.crl() & (RTOFF | CNF) == RTOFF {
                        self.pending_divider = None;
                        Phase::Ready(source)
                    } else if now.wrapping_sub(since) >= SYNC_TIMEOUT_MS {
                        return Err(HalError::Timeout);
                    } else {
                        self.phase
                    }
                }
                Phase::Ready(source) => {
                    let bdcr = self.io.bdcr();
                    if !self.running(source) || selected(bdcr) != Some(source) || bdcr & RTCEN == 0
                    {
                        return Err(HalError::NotAttached);
                    }
                    self.phase
                }
                Phase::Failed { since, .. } if now.wrapping_sub(since) >= RETRY_MS => Phase::Start,
                Phase::Failed { .. } => self.phase,
            };
            Ok(next)
        }

        fn poll(&mut self, now_ms: u32) -> Source {
            self.phase = self.step(now_ms).unwrap_or_else(|error| Phase::Failed {
                since: now_ms,
                error,
            });
            match self.phase {
                Phase::Ready(source) => source,
                Phase::Failed { .. } => Source::Unavailable,
                _ => Source::Starting,
            }
        }

        fn read_seconds(&self) -> Result<Option<u32>, HalError> {
            match self.phase {
                Phase::Ready(_) if self.io.crl() & (RSF | RTOFF | CNF) == RSF | RTOFF => {
                    self.io.counter().map(Some)
                }
                Phase::Ready(_) => Err(HalError::Busy),
                Phase::Failed { error, .. } => Err(error),
                _ => Ok(None),
            }
        }

        fn set_seconds(&mut self, seconds: u32) -> Result<(), HalError> {
            if !matches!(self.phase, Phase::Ready(_)) {
                return Err(HalError::NotAttached);
            }
            if self.io.crl() & (RSF | RTOFF | CNF) != RSF | RTOFF {
                return Err(HalError::Busy);
            }
            self.io.set_counter(seconds)?;
            // A counter write propagates across the RTC clock domain. Bound
            // synchronous shell writes; poll startup separately. No wait is
            // performed in an interrupt-disabled region.
            if !(0..16_384).any(|_| self.io.crl() & (RSF | RTOFF | CNF) == RSF | RTOFF) {
                return Err(HalError::Timeout);
            }
            let value = self.io.counter()?;
            if value == seconds || value == seconds.wrapping_add(1) {
                Ok(())
            } else {
                Err(HalError::ProtocolError)
            }
        }
    }

    #[cfg(all(target_arch = "arm", not(feature = "qemu")))]
    mod hardware {
        use super::*;
        use crate::stm32f1xx_hal::pac;

        struct Registers {
            rtc: pac::RTC,
            pwr: pac::PWR,
            // Retain exclusive ownership, but never write the backup registers.
            _bkp: pac::BKP,
        }

        impl Registers {
            fn rcc() -> &'static pac::rcc::RegisterBlock {
                // The board has already configured RCC. RTC touches only
                // APB1 gate bits, the RTC oscillator controls and BDCR.
                unsafe { &*pac::RCC::ptr() }
            }

            fn backup_write(
                &self,
                f: impl FnOnce() -> Result<(), HalError>,
            ) -> Result<(), HalError> {
                let was_unlocked = self.pwr.cr().read().dbp().bit_is_set();
                if !was_unlocked {
                    self.pwr.cr().modify(|_, w| w.dbp().set_bit());
                }
                // Allow the APB write protection bit to reach the backup domain.
                let _ = self.pwr.cr().read().bits();
                let result = if self.pwr.cr().read().dbp().bit_is_set() {
                    f()
                } else {
                    Err(HalError::ProtocolError)
                };
                // RM0008's PWR_CR.DBP description requires the bit to
                // remain set when HSE/128 is the retained RTC source.
                if !was_unlocked && selected(self.bdcr()) != Some(Source::HseDiv128) {
                    self.pwr.cr().modify(|_, w| w.dbp().clear_bit());
                }
                result
            }

            fn configure(&self, f: impl FnOnce()) -> Result<(), HalError> {
                if self.crl() & (RTOFF | CNF) != RTOFF {
                    return Err(HalError::Busy);
                }
                self.backup_write(|| {
                    self.rtc
                        .crl()
                        .write(|w| unsafe { w.bits(EVENT_FLAGS | RSF | CNF) });
                    if self.crl() & CNF == 0 {
                        return Err(HalError::ProtocolError);
                    }
                    f();
                    // Setting event flags to one preserves their state.
                    self.rtc
                        .crl()
                        .write(|w| unsafe { w.bits(EVENT_FLAGS | RSF) });
                    // Relocking DBP any earlier leaves CRL.RTOFF stuck low
                    // on the Z400 and drops the write, even with LSE ready.
                    finish_write(|| self.crl())
                })
            }
        }

        impl Io for Registers {
            fn enable_access(&mut self) -> Result<(), HalError> {
                let rcc = Self::rcc();
                cortex_m::interrupt::free(|_| {
                    rcc.apb1enr()
                        .modify(|_, w| w.bkpen().set_bit().pwren().set_bit());
                });
                let gates = rcc.apb1enr().read();
                if gates.bkpen().bit_is_set() && gates.pwren().bit_is_set() {
                    Ok(())
                } else {
                    Err(HalError::Unsupported)
                }
            }

            fn bdcr(&self) -> u32 {
                Self::rcc().bdcr().read().bits()
            }

            fn set_bdcr(&mut self, set: u32) -> Result<(), HalError> {
                // Only these controls belong to this driver. In particular
                // BDRST is never asserted, even when the oscillator fails.
                if set & !(LSEON | RTCEN | RTCSEL) != 0 {
                    return Err(HalError::ProtocolError);
                }
                self.backup_write(|| {
                    cortex_m::interrupt::free(|_| {
                        let old = self.bdcr();
                        if old & BDRST != 0
                            || (set & RTCSEL != 0
                                && old & RTCSEL != 0
                                && old & RTCSEL != set & RTCSEL)
                        {
                            return Err(HalError::Busy);
                        }
                        let value = (old | set) & !BDRST;
                        Self::rcc().bdcr().write(|w| unsafe { w.bits(value) });
                        if self.bdcr() & set == set {
                            Ok(())
                        } else {
                            Err(HalError::ProtocolError)
                        }
                    })
                })
            }

            fn start_lsi(&mut self) {
                // IWDG may have already enabled LSI. Never disable it or touch
                // its reset status flags.
                cortex_m::interrupt::free(|_| {
                    Self::rcc().csr().modify(|_, w| w.lsion().set_bit());
                });
            }
            fn lsi_ready(&self) -> bool {
                Self::rcc().csr().read().lsirdy().bit_is_set()
            }
            fn hse_ready(&self) -> bool {
                Self::rcc().cr().read().hserdy().bit_is_set()
            }
            fn crl(&self) -> u32 {
                self.rtc.crl().read().bits()
            }

            fn clear_sync(&mut self) -> Result<(), HalError> {
                // Preserve event flags and avoid completing an interrupted
                // configuration by some previous owner.
                if self.crl() & (RTOFF | CNF) != RTOFF {
                    return Err(HalError::Busy);
                }
                self.backup_write(|| {
                    self.rtc.crl().write(|w| unsafe { w.bits(EVENT_FLAGS) });
                    Ok(())
                })
            }

            fn set_prescaler(&mut self, divider: u32) -> Result<(), HalError> {
                self.configure(|| {
                    self.rtc.prlh().write(|w| unsafe { w.bits(divider >> 16) });
                    self.rtc
                        .prll()
                        .write(|w| unsafe { w.bits(divider & 0xffff) });
                })
            }

            fn counter(&self) -> Result<u32, HalError> {
                // The seconds counter updates independently of the APB bus.
                // Repeat if the low-word read straddles its rollover.
                for _ in 0..4 {
                    let high = self.rtc.cnth().read().bits() & 0xffff;
                    let low = self.rtc.cntl().read().bits() & 0xffff;
                    if self.rtc.cnth().read().bits() & 0xffff == high {
                        return Ok((high << 16) | low);
                    }
                }
                Err(HalError::Busy)
            }

            fn set_counter(&mut self, seconds: u32) -> Result<(), HalError> {
                self.configure(|| {
                    self.rtc.cnth().write(|w| unsafe { w.bits(seconds >> 16) });
                    self.rtc
                        .cntl()
                        .write(|w| unsafe { w.bits(seconds & 0xffff) });
                })
            }
        }

        pub struct Stm32Rtc {
            driver: Driver<Registers>,
        }

        impl Stm32Rtc {
            pub const fn new(rtc: pac::RTC, bkp: pac::BKP, pwr: pac::PWR) -> Self {
                Self {
                    driver: Driver::new(Registers {
                        rtc,
                        pwr,
                        _bkp: bkp,
                    }),
                }
            }

            pub fn poll(&mut self, now_ms: u32) -> Source {
                self.driver.poll(now_ms)
            }

            pub fn read_seconds(&mut self) -> Result<Option<u32>, HalError> {
                self.driver.read_seconds()
            }

            pub fn set_seconds(&mut self, seconds: u32) -> Result<(), HalError> {
                self.driver.set_seconds(seconds)
            }
        }
    }

    #[cfg(all(target_arch = "arm", not(feature = "qemu")))]
    pub use hardware::Stm32Rtc;

    #[cfg(test)]
    mod tests {
        use super::*;

        struct Mock {
            bdcr: u32,
            crl: u32,
            seconds: u32,
            lsi_started: bool,
            lsi_ready: bool,
            hse_ready: bool,
            divider: Option<u32>,
            counter_writes: u32,
        }

        impl Mock {
            fn new(bdcr: u32) -> Self {
                Self {
                    bdcr,
                    crl: RTOFF | EVENT_FLAGS,
                    seconds: 1_798_000_000,
                    lsi_started: false,
                    lsi_ready: false,
                    hse_ready: false,
                    divider: None,
                    counter_writes: 0,
                }
            }
        }

        impl Io for Mock {
            fn enable_access(&mut self) -> Result<(), HalError> {
                Ok(())
            }
            fn bdcr(&self) -> u32 {
                self.bdcr
            }
            fn set_bdcr(&mut self, set: u32) -> Result<(), HalError> {
                assert_eq!(set & BDRST, 0);
                assert!(set & RTCSEL == 0 || self.bdcr & RTCSEL == 0);
                self.bdcr |= set;
                Ok(())
            }
            fn start_lsi(&mut self) {
                self.lsi_started = true;
            }
            fn lsi_ready(&self) -> bool {
                self.lsi_ready
            }
            fn hse_ready(&self) -> bool {
                self.hse_ready
            }
            fn crl(&self) -> u32 {
                self.crl
            }
            fn clear_sync(&mut self) -> Result<(), HalError> {
                assert_eq!(self.crl & (RTOFF | CNF), RTOFF);
                self.crl &= !RSF;
                Ok(())
            }
            fn set_prescaler(&mut self, divider: u32) -> Result<(), HalError> {
                self.divider = Some(divider);
                self.crl &= !RTOFF;
                Ok(())
            }
            fn counter(&self) -> Result<u32, HalError> {
                Ok(self.seconds)
            }
            fn set_counter(&mut self, seconds: u32) -> Result<(), HalError> {
                self.seconds = seconds;
                self.counter_writes += 1;
                Ok(())
            }
        }

        #[test]
        fn config_exit_waits_for_write_completion_and_times_out_on_a_stopped_clock() {
            let mut trace = [CNF | RTOFF, RSF, RSF | EVENT_FLAGS, RTOFF | RSF].into_iter();
            assert_eq!(finish_write(|| trace.next().unwrap()), Ok(()));
            assert_eq!(trace.next(), None);
            assert_eq!(finish_write(|| RSF | EVENT_FLAGS), Err(HalError::Timeout));
        }

        #[test]
        fn retry_finishes_a_fresh_prescaler_but_preserves_a_retained_one() {
            for fresh in [false, true] {
                let mut d = Driver::new(Mock::new(if fresh {
                    LSERDY
                } else {
                    RTCEN | LSERDY | LSEON | bits(Source::Lse)
                }));
                d.poll(0);
                d.poll(100);
                assert_eq!(d.poll(400), Source::Unavailable);
                assert_eq!(d.read_seconds(), Err(HalError::Timeout));
                assert_eq!(d.poll(1399), Source::Unavailable);
                assert_eq!(d.poll(1400), Source::Starting);
                d.poll(1500);
                d.poll(1600);
                d.io.crl |= RSF;
                d.poll(1700);
                d.io.crl |= RTOFF;
                assert_eq!(d.poll(1800), Source::Lse);
                assert_eq!(d.io.divider, fresh.then_some(32767));
                assert_eq!(d.io.counter_writes, 0);
            }
        }

        #[test]
        fn fresh_domain_selects_lse_only_after_ready() {
            let mut d = Driver::new(Mock::new(0));
            assert_eq!(d.poll(0), Source::Starting);
            assert_eq!(d.io.bdcr, LSEON);
            d.poll(4000);
            assert_eq!(selected(d.io.bdcr), None);
            d.io.bdcr |= LSERDY;
            assert_eq!(d.poll(4300), Source::Starting);
            assert_eq!(selected(d.io.bdcr), Some(Source::Lse));
            assert_eq!(d.io.divider, None);
            d.io.crl |= RSF;
            assert_eq!(d.poll(4350), Source::Starting);
            assert_eq!(d.io.divider, Some(32_767));
            d.io.crl |= RTOFF;
            assert_eq!(d.poll(4400), Source::Lse);
            assert_eq!(d.read_seconds(), Ok(Some(1_798_000_000)));
            d.set_seconds(1_799_000_000).unwrap();
            assert_eq!(d.read_seconds(), Ok(Some(1_799_000_000)));
            assert_eq!(d.io.counter_writes, 1);
            assert_eq!(d.io.crl & EVENT_FLAGS, EVENT_FLAGS);
        }

        #[test]
        fn existing_rtc_keeps_source_divider_and_counter() {
            let old = LSEON | LSERDY | RTCEN | (1 << 8) | (1 << 2);
            let mut d = Driver::new(Mock::new(old));
            assert_eq!(d.poll(0), Source::Starting);
            assert_eq!(d.poll(50), Source::Starting);
            d.io.crl |= RSF;
            assert_eq!(d.poll(100), Source::Lse);
            assert_eq!(d.io.bdcr, old);
            assert_eq!(d.io.divider, None);
            assert_eq!(d.io.counter_writes, 0);
            assert_eq!(d.read_seconds(), Ok(Some(1_798_000_000)));
        }

        #[test]
        fn retained_write_must_finish_before_clearing_sync_flag() {
            let old = LSEON | LSERDY | RTCEN | 1 << 8;
            let mut d = Driver::new(Mock::new(old));
            d.io.crl = RSF | EVENT_FLAGS;
            d.poll(0);
            assert_eq!(d.poll(50), Source::Starting);
            assert_eq!(d.io.crl & RSF, RSF);
            assert_eq!(d.poll(100), Source::Starting);
            d.io.crl |= RTOFF;
            assert_eq!(d.poll(150), Source::Starting);
            assert_eq!(d.io.crl & RSF, 0);
            d.io.crl |= RSF;
            assert_eq!(d.poll(200), Source::Lse);
            assert_eq!(d.io.counter_writes, 0);
            assert_eq!(d.io.divider, None);
        }

        #[test]
        fn new_domain_can_fall_back_to_lsi_but_existing_source_cannot_switch() {
            let mut d = Driver::new(Mock::new(0));
            let start = u32::MAX - 100;
            d.poll(start);
            assert_eq!(d.poll(start.wrapping_add(LSE_TIMEOUT_MS)), Source::Starting);
            assert!(d.io.lsi_started);
            assert_eq!(selected(d.io.bdcr), None);
            d.io.lsi_ready = true;
            d.poll(4950);
            d.io.crl |= RSF;
            d.poll(5000);
            assert_eq!(d.io.divider, Some(39_999));
            d.io.crl |= RTOFF;
            assert_eq!(d.poll(5050), Source::Lsi);
            assert_eq!(selected(d.io.bdcr), Some(Source::Lsi));

            let mut retained = Driver::new(Mock::new(RTCEN | 1 << 8));
            retained.poll(0);
            assert_eq!(retained.poll(LSE_TIMEOUT_MS), Source::Unavailable);
            assert!(!retained.io.lsi_started);
            assert_eq!(selected(retained.io.bdcr), Some(Source::Lse));
            assert_eq!(retained.io.divider, None);
        }

        #[test]
        fn stuck_sync_or_unready_lsi_terminates_without_counter_writes() {
            let mut d = Driver::new(Mock::new(LSERDY));
            d.poll(0);
            d.poll(50);
            assert_eq!(d.poll(50 + SYNC_TIMEOUT_MS), Source::Unavailable);
            assert_eq!(d.io.counter_writes, 0);
            assert_eq!(d.set_seconds(123), Err(HalError::NotAttached));

            let mut d = Driver::new(Mock::new(0));
            d.poll(0);
            d.poll(LSE_TIMEOUT_MS);
            assert_eq!(
                d.poll(LSE_TIMEOUT_MS + OTHER_CLOCK_TIMEOUT_MS),
                Source::Unavailable
            );
            assert_eq!(selected(d.io.bdcr), None);
        }
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
pub use implementation::Stm32Rtc;
