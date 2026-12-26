//! Local civil date/time, software fallback and daily alarm policy.
use core::fmt;
use gienah_os_core::hal::HalError;

const DAY: u32 = 86_400;
const MIN_SECONDS: u32 = 946_684_800; // 2000-01-01
const SYNC_RETRY_MS: u32 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Starting,
    Lse,
    Lsi,
    HseDiv128,
    Unavailable,
    Software,
}

impl Source {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Starting => "STARTING",
            Self::Lse => "LSE",
            Self::Lsi => "LSI",
            Self::HseDiv128 => "HSE/128",
            Self::Unavailable => "UNAVAILABLE",
            Self::Software => "SOFTWARE",
        }
    }
    const fn hardware(self) -> bool {
        matches!(self, Self::Lse | Self::Lsi | Self::HseDiv128)
    }
}

/// Seconds represent host-local civil dates with the Unix epoch convention.
/// Time-zone and daylight-saving calculations belong to the host.
pub trait ClockBackend: Send {
    fn poll(&mut self, now_ms: u32) -> Source;
    fn read_seconds(&mut self) -> Result<Option<u32>, HalError>;
    fn set_seconds(&mut self, seconds: u32) -> Result<(), HalError>;
}

pub struct SoftwareClock;
impl ClockBackend for SoftwareClock {
    fn poll(&mut self, _: u32) -> Source {
        Source::Software
    }
    fn read_seconds(&mut self) -> Result<Option<u32>, HalError> {
        Ok(None)
    }
    fn set_seconds(&mut self, _: u32) -> Result<(), HalError> {
        Err(HalError::Unsupported)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

const fn leap(year: u16) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}
fn month_days(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}
impl DateTime {
    /// Counter range is 2000-01-01 through 2106-02-07 06:28:15.
    pub fn to_seconds(self) -> Option<u32> {
        if !(2000..=2106).contains(&self.year)
            || self.day == 0
            || self.day > month_days(self.year, self.month)
            || self.hour > 23
            || self.minute > 59
            || self.second > 59
        {
            return None;
        }
        let mut days = 0u32;
        for year in 2000..self.year {
            days += if leap(year) { 366 } else { 365 };
        }
        for month in 1..self.month {
            days += u32::from(month_days(self.year, month));
        }
        days += u32::from(self.day - 1);
        let seconds = u64::from(MIN_SECONDS)
            + u64::from(days) * u64::from(DAY)
            + u64::from(self.hour) * 3600
            + u64::from(self.minute) * 60
            + u64::from(self.second);
        u32::try_from(seconds).ok()
    }

    pub fn from_seconds(seconds: u32) -> Option<Self> {
        let relative = seconds.checked_sub(MIN_SECONDS)?;
        let mut days = relative / DAY;
        let mut year = 2000;
        loop {
            let count = if leap(year) { 366 } else { 365 };
            if days < count {
                break;
            }
            days -= count;
            year += 1;
        }
        let mut month = 1;
        loop {
            let count = u32::from(month_days(year, month));
            if days < count {
                break;
            }
            days -= count;
            month += 1;
        }
        let time = relative % DAY;
        Some(Self {
            year,
            month,
            day: (days + 1) as u8,
            hour: (time / 3600) as u8,
            minute: (time / 60 % 60) as u8,
            second: (time % 60) as u8,
        })
    }

    /// Change a single draft field without rolling unrelated fields. Shorter
    /// months clamp the day, so February remains valid when leaving a leap year.
    pub(crate) fn adjust(self, field: u8, by: i8) -> Self {
        let wrap = |value: u8, min: u8, size: u8| {
            (i16::from(value) - i16::from(min) + i16::from(by)).rem_euclid(i16::from(size)) as u8
                + min
        };
        let mut next = self;
        match field {
            0 => next.year = 2000 + u16::from(wrap((self.year - 2000) as u8, 0, 107)),
            1 => next.month = wrap(self.month, 1, 12),
            2 => next.day = wrap(self.day, 1, month_days(self.year, self.month)),
            3 => next.hour = wrap(self.hour, 0, 24),
            4 => next.minute = wrap(self.minute, 0, 60),
            5 => next.second = wrap(self.second, 0, 60),
            _ => return self,
        }
        next.day = next.day.min(month_days(next.year, next.month));
        // The 32-bit counter ends during February 2106.
        if next.to_seconds().is_some() {
            next
        } else {
            self
        }
    }

    /// Monday 1 through Sunday 7. Invalid dates return zero.
    pub fn weekday(&self) -> u8 {
        self.to_seconds()
            .map_or(0, |seconds| ((seconds / DAY + 3) % 7 + 1) as u8)
    }
}
impl fmt::Display for DateTime {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alarm {
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub enabled: bool,
}
impl Alarm {
    fn seconds(self) -> Option<u32> {
        if self.hour > 23 || self.minute > 59 || self.second > 59 {
            return None;
        }
        Some(u32::from(self.hour) * 3600 + u32::from(self.minute) * 60 + u32::from(self.second))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub source: Source,
    pub time: Option<DateTime>,
    pub alarm: Option<Alarm>,
    pub hardware_error: Option<HalError>,
}

pub struct Clock<B: ClockBackend> {
    backend: B,
    source: Source,
    seconds: Option<u32>,
    fractional_ms: u32,
    last_tick: Option<u32>,
    pending_sync: bool,
    last_sync_attempt: Option<u32>,
    hardware_error: Option<HalError>,
    alarm: Option<Alarm>,
    last_alarm_day: Option<u32>,
}

impl<B: ClockBackend> Clock<B> {
    pub const fn new(backend: B) -> Self {
        Self {
            backend,
            source: Source::Starting,
            seconds: None,
            fractional_ms: 0,
            last_tick: None,
            pending_sync: false,
            last_sync_attempt: None,
            hardware_error: None,
            alarm: None,
            last_alarm_day: None,
        }
    }

    pub fn snapshot(&self) -> Status {
        Status {
            source: self.source,
            time: self.seconds.and_then(DateTime::from_seconds),
            alarm: self.alarm,
            hardware_error: self.hardware_error,
        }
    }

    fn advance_software(&mut self, now_ms: u32) {
        let previous = self.last_tick.replace(now_ms).unwrap_or(now_ms);
        let ms = u64::from(now_ms.wrapping_sub(previous)) + u64::from(self.fractional_ms);
        self.fractional_ms = (ms % 1000) as u32;
        if let Some(seconds) = self.seconds {
            self.seconds = seconds.checked_add((ms / 1000) as u32);
        }
    }

    fn sync_hardware(&mut self, now_ms: u32, source: Source) {
        if self.pending_sync {
            if let Some(seconds) = self.seconds {
                if self
                    .last_sync_attempt
                    .map_or(true, |last| now_ms.wrapping_sub(last) >= SYNC_RETRY_MS)
                {
                    self.last_sync_attempt = Some(now_ms);
                    match self.backend.set_seconds(seconds) {
                        Ok(()) => {
                            self.pending_sync = false;
                            self.hardware_error = None;
                            self.source = source;
                            self.fractional_ms = 0;
                            return;
                        }
                        Err(error) => self.hardware_error = Some(error),
                    }
                }
                self.source = Source::Software;
                return;
            }
            self.pending_sync = false;
        }
        match self.backend.read_seconds() {
            Ok(Some(seconds)) if seconds >= MIN_SECONDS => {
                if self.seconds != Some(seconds) || self.source != source {
                    self.fractional_ms = 0;
                }
                self.seconds = Some(seconds);
                self.hardware_error = None;
                self.source = source;
            }
            Ok(_) => {
                // A reset counter cannot replace a running fallback clock.
                self.hardware_error = None;
                self.source = if self.seconds.is_some() {
                    Source::Software
                } else {
                    source
                };
            }
            Err(error) => {
                self.hardware_error = Some(error);
                self.source = Source::Software;
            }
        }
    }

    /// Returns true once when the daily alarm becomes due. Output policy
    /// and the shared clock lock are owned by the caller.
    pub fn poll(&mut self, now_ms: u32) -> bool {
        let previous = self.seconds;
        self.advance_software(now_ms);
        let source = self.backend.poll(now_ms);
        if source.hardware() {
            self.sync_hardware(now_ms, source);
        } else {
            self.source = if source == Source::Starting && self.seconds.is_none() {
                Source::Starting
            } else {
                Source::Software
            };
            if source == Source::Unavailable {
                self.hardware_error = Some(
                    self.backend
                        .read_seconds()
                        .err()
                        .unwrap_or(HalError::NotAttached),
                );
            }
        }
        self.alarm_due(previous)
    }

    fn alarm_due(&mut self, previous: Option<u32>) -> bool {
        let (Some(alarm), Some(previous), Some(now)) = (self.alarm, previous, self.seconds) else {
            return false;
        };
        // Ignore backward corrections and jumps spanning old alarm times.
        if !alarm.enabled || now <= previous || now - previous > 120 {
            return false;
        }
        let Some(second) = alarm.seconds() else {
            return false;
        };
        let mut day = now / DAY;
        let mut due = u64::from(day) * u64::from(DAY) + u64::from(second);
        if due > u64::from(now) {
            day -= 1;
            due -= u64::from(DAY);
        }
        if due > u64::from(previous) && self.last_alarm_day != Some(day) {
            self.last_alarm_day = Some(day);
            true
        } else {
            false
        }
    }

    /// Keep the requested time in software while the oscillator starts or
    /// hardware fails, retrying synchronization after recovery.
    pub fn set_time(&mut self, now_ms: u32, time: DateTime) -> Result<(), HalError> {
        self.seconds = Some(time.to_seconds().ok_or(HalError::InvalidChannel)?);
        self.fractional_ms = 0;
        self.last_tick = Some(now_ms);
        self.pending_sync = true;
        self.last_sync_attempt = None;
        let source = self.backend.poll(now_ms);
        if source.hardware() {
            self.sync_hardware(now_ms, source);
        } else {
            self.source = Source::Software;
            if source == Source::Unavailable {
                self.hardware_error = Some(
                    self.backend
                        .read_seconds()
                        .err()
                        .unwrap_or(HalError::NotAttached),
                );
            }
        }
        Ok(())
    }

    pub fn set_alarm(&mut self, hour: u8, minute: u8, enabled: bool) -> bool {
        self.set_alarm_at(Alarm {
            hour,
            minute,
            second: 0,
            enabled,
        })
        .is_ok()
    }

    pub(crate) fn set_alarm_at(&mut self, alarm: Alarm) -> Result<(), HalError> {
        let second = alarm.seconds().ok_or(HalError::InvalidChannel)?;
        if self.alarm.and_then(Alarm::seconds) != Some(second) {
            self.last_alarm_day = None;
        }
        self.alarm = Some(alarm);
        Ok(())
    }

    pub fn enable_alarm(&mut self, enabled: bool) -> Result<(), HalError> {
        if let Some(alarm) = self.alarm.as_mut() {
            alarm.enabled = enabled;
            Ok(())
        } else if enabled {
            Err(HalError::NotAttached)
        } else {
            Ok(())
        }
    }

    pub fn clear_alarm(&mut self) {
        self.alarm = None;
        self.last_alarm_day = None;
    }

    /// Return an owned reply so the caller can format it outside the clock lock.
    pub fn command(&mut self, now_ms: u32, args: &str) -> CommandReply {
        let result = match args.trim() {
            "" | "status" | "alarm" => Ok(()),
            "alarm on" => self.enable_alarm(true),
            "alarm off" => self.enable_alarm(false),
            "alarm clear" => {
                self.clear_alarm();
                Ok(())
            }
            args => {
                if let Some(value) = args.strip_prefix("set ") {
                    match parse_datetime(value.trim()) {
                        Some(value) => self.set_time(now_ms, value),
                        None => return CommandReply::Usage,
                    }
                } else if let Some(value) = args.strip_prefix("alarm ") {
                    let value = value.trim();
                    let value = value.strip_prefix("set ").unwrap_or(value).trim();
                    match parse_clock(value, false) {
                        Some((hour, minute, second)) => self.set_alarm_at(Alarm {
                            hour,
                            minute,
                            second,
                            enabled: true,
                        }),
                        None => return CommandReply::Usage,
                    }
                } else {
                    return CommandReply::Usage;
                }
            }
        };
        match result {
            Ok(()) => CommandReply::Status(self.snapshot()),
            Err(error) => CommandReply::Error(error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandReply {
    Status(Status),
    Usage,
    Error(HalError),
}

impl fmt::Display for CommandReply {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => out.write_str(
                "Usage: rtc [status|set YYYY-MM-DD HH:MM:SS|alarm [HH:MM[:SS]|on|off|clear]]",
            ),
            Self::Error(error) => write!(out, "rtc error={error:?}"),
            Self::Status(status) => {
                write!(out, "rtc source={} time=", status.source.name())?;
                match status.time {
                    Some(time) => write!(out, "{time}")?,
                    None => out.write_str("unset")?,
                }
                out.write_str(" alarm=")?;
                match status.alarm {
                    Some(a) => write!(
                        out,
                        "{:02}:{:02}:{:02} enabled={}",
                        a.hour,
                        a.minute,
                        a.second,
                        if a.enabled { "on" } else { "off" }
                    )?,
                    None => out.write_str("unset enabled=off")?,
                }
                if let Some(error) = status.hardware_error {
                    write!(out, " hardware_error={error:?}")?;
                }
                Ok(())
            }
        }
    }
}

fn digits(bytes: &[u8]) -> Option<u16> {
    let mut value = 0u16;
    for &digit in bytes {
        if !digit.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u16::from(digit - b'0');
    }
    Some(value)
}
fn parse_clock(value: &str, require_seconds: bool) -> Option<(u8, u8, u8)> {
    let bytes = value.as_bytes();
    if (bytes.len() != 5 && bytes.len() != 8)
        || (require_seconds && bytes.len() != 8)
        || bytes[2] != b':'
        || (bytes.len() == 8 && bytes[5] != b':')
    {
        return None;
    }
    Some((
        digits(&bytes[..2])? as u8,
        digits(&bytes[3..5])? as u8,
        if bytes.len() == 8 {
            digits(&bytes[6..])? as u8
        } else {
            0
        },
    ))
}
fn parse_datetime(value: &str) -> Option<DateTime> {
    let bytes = value.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b' ' | b'T')
    {
        return None;
    }
    let (hour, minute, second) = parse_clock(core::str::from_utf8(&bytes[11..]).ok()?, true)?;
    Some(DateTime {
        year: digits(&bytes[..4])?,
        month: digits(&bytes[5..7])? as u8,
        day: digits(&bytes[8..10])? as u8,
        hour,
        minute,
        second,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn date(value: &str) -> DateTime {
        parse_datetime(value).unwrap()
    }

    #[test]
    fn editor_clamps_day_and_avoids_invalid_counter_values() {
        let t = DateTime {
            year: 2028,
            month: 2,
            day: 29,
            hour: 23,
            minute: 0,
            second: 59,
        };
        assert_eq!(t.adjust(0, 1).day, 28);
        assert_eq!(t.adjust(3, 1).hour, 0);
        assert_eq!(t.adjust(4, -1).minute, 59);
        assert_eq!(t.adjust(5, 1).second, 0);
        assert_eq!(t.adjust(2, 1).day, 1);
        let end = DateTime::from_seconds(u32::MAX).unwrap();
        assert_eq!(end.adjust(5, 1), end);
    }

    #[test]
    fn gregorian_dates_and_counter_limits() {
        let start = date("2000-01-01 00:00:00");
        let end = date("2106-02-07 06:28:15");
        assert_eq!(start.weekday(), 6);
        assert_eq!(date("2026-12-27 00:00:00").weekday(), 7);
        assert_eq!(start.to_seconds(), Some(MIN_SECONDS));
        assert_eq!(end.to_seconds(), Some(u32::MAX));
        for value in [
            start,
            date("2000-02-29 23:59:59"),
            date("2024-02-29T12:34:56"),
            date("2100-03-01 00:00:00"),
            end,
        ] {
            assert_eq!(
                DateTime::from_seconds(value.to_seconds().unwrap()),
                Some(value)
            );
        }
        for invalid in [
            "1999-12-31 23:59:59",
            "2100-02-29 00:00:00",
            "2024-04-31 10:00:00",
            "2026-12-26 24:00:00",
            "2106-02-07 06:28:16",
        ] {
            assert_eq!(date(invalid).to_seconds(), None);
        }
        assert_eq!(DateTime::from_seconds(MIN_SECONDS - 1), None);
        assert!(parse_datetime("2026-12-26 界").is_none());
    }

    #[test]
    fn software_time_wraps_ticks_and_alarm_is_daily() {
        let mut clock = Clock::new(SoftwareClock);
        let start = u32::MAX - 600;
        assert!(!clock.poll(start));
        assert_eq!(clock.snapshot().time, None);
        clock.set_time(start, date("2026-12-26 23:59:58")).unwrap();
        assert!(clock.set_alarm(0, 0, true));
        assert!(!clock.poll(start.wrapping_add(1950)));
        assert!(clock.poll(start.wrapping_add(2100)));
        assert!(!clock.poll(start.wrapping_add(2200)));
        assert_eq!(clock.snapshot().time, Some(date("2026-12-27 00:00:00")));
        clock.set_time(2500, date("2026-12-26 23:59:59")).unwrap();
        assert!(!clock.poll(3500));
        clock.set_time(3800, date("2026-12-27 23:59:59")).unwrap();
        assert!(clock.poll(4800));
        clock.enable_alarm(false).unwrap();
        clock.set_time(5000, date("2026-12-28 23:59:59")).unwrap();
        assert!(!clock.poll(6000));
    }

    #[test]
    fn strict_commands_preserve_invalid_settings() {
        let mut clock = Clock::new(SoftwareClock);
        assert_eq!(
            clock.command(0, "alarm on"),
            CommandReply::Error(HalError::NotAttached)
        );
        assert_eq!(clock.command(0, "set 2026-12-26"), CommandReply::Usage);
        assert!(matches!(
            clock.command(0, "set 2026-02-30 00:00:00"),
            CommandReply::Error(_)
        ));
        assert_eq!(clock.snapshot().time, None);
        assert!(matches!(
            clock.command(0, "alarm 24:00"),
            CommandReply::Error(_)
        ));
        assert_eq!(clock.snapshot().alarm, None);
        assert!(matches!(
            clock.command(0, "alarm set 07:30:15"),
            CommandReply::Status(_)
        ));
        assert_eq!(clock.snapshot().alarm.unwrap().second, 15);
        assert!(matches!(
            clock.command(0, "alarm clear"),
            CommandReply::Status(_)
        ));
        assert_eq!(clock.snapshot().alarm, None);
    }

    struct FakeRtc {
        source: Source,
        seconds: Option<u32>,
        fail: bool,
        writes: u32,
    }
    impl ClockBackend for FakeRtc {
        fn poll(&mut self, _: u32) -> Source {
            self.source
        }
        fn read_seconds(&mut self) -> Result<Option<u32>, HalError> {
            if self.fail {
                Err(HalError::Timeout)
            } else {
                Ok(self.seconds)
            }
        }
        fn set_seconds(&mut self, seconds: u32) -> Result<(), HalError> {
            self.writes += 1;
            if self.fail {
                Err(HalError::Timeout)
            } else {
                self.seconds = Some(seconds);
                Ok(())
            }
        }
    }

    #[test]
    fn setting_during_startup_or_failure_preserves_local_time() {
        let mut clock = Clock::new(FakeRtc {
            source: Source::Starting,
            seconds: None,
            fail: false,
            writes: 0,
        });
        let date = date("2026-12-26 12:00:00");
        clock.set_time(100, date).unwrap();
        assert_eq!(clock.snapshot().source, Source::Software);
        clock.backend.source = Source::Lse;
        clock.backend.fail = true;
        clock.poll(1100);
        assert_eq!(clock.backend.writes, 1);
        assert_eq!(clock.snapshot().hardware_error, Some(HalError::Timeout));
        clock.poll(1200);
        assert_eq!(clock.backend.writes, 1);
        clock.backend.fail = false;
        clock.poll(2100);
        assert_eq!(clock.backend.writes, 2);
        assert_eq!(clock.backend.seconds, Some(date.to_seconds().unwrap() + 2));
        assert_eq!(clock.snapshot().source, Source::Lse);
        clock.backend.fail = true;
        clock.poll(3100);
        assert_eq!(clock.snapshot().source, Source::Software);
        assert_eq!(clock.seconds, Some(date.to_seconds().unwrap() + 3));
    }
}
