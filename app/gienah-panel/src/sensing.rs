//! Independent light and motion acquisition and panel theme selection.
//!
//! The sensor task owns its hardware and keeps all I/O outside the short
//! critical section used to publish a coherent snapshot for the UI and Shell.

mod kalman;
mod motion;
pub(crate) mod storage;

use core::{cell::UnsafeCell, fmt::Write};
use gienah_drivers::{MotionSample, Mpu6050};
use gienah_os_core::{
    cell::SyncCell,
    device::{self, DeviceHandle},
    hal::HalError,
    io::IoOptions,
    kernel::{config::TICK_RATE_HZ, port, tick_count, Timeout},
    periodic::PeriodicTask,
    resource::Owner,
    watchdog,
};
use motion::Processor;
use storage::Record;

pub const LIGHT_THRESHOLD_RAW: u16 = 1800;
pub const DARK_THRESHOLD_RAW: u16 = 2600;
pub const LIGHT_AVERAGE_SAMPLES: usize = 4;
pub const LIGHT_STABLE_MS: u32 = 300;

const ADC_MAX: u16 = 4095;
const PERIOD_TICKS: u32 = 50;
const MAX_LIGHT_GAP: u32 = 3 * PERIOD_TICKS;
const MPU_ADDRESS: u8 = 0x68;
const RETRY_TICKS: u32 = TICK_RATE_HZ;
const SETTLE_TICKS: u32 = (Mpu6050::SETTLE_MS * TICK_RATE_HZ).div_ceil(1000);
const STABLE_TICKS: u32 = (LIGHT_STABLE_MS * TICK_RATE_HZ).div_ceil(1000);

/// ADC sampling interface for LS1. The board returns an unscaled 12-bit
/// measurement: high means dark, low means bright.
pub trait Light: Send + 'static {
    fn read_raw(&mut self) -> Result<u16, HalError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Readings {
    /// Latest valid unsmoothed ADC sample.
    pub raw: Option<u16>,
    /// Relative brightness derived from the filtered ADC sample, 0..100.
    pub light_pct: Option<u8>,
    pub dark: bool,
    pub automatic: bool,
    /// Calibrated and filtered data used by the display and the status command.
    pub motion: Option<MotionSample>,
    pub motion_heading: &'static str,
    pub address: Option<u8>,
    /// Count of successful motion measurements.
    pub samples: u32,
    pub light_samples: u32,
}

impl Readings {
    const fn new() -> Self {
        Self {
            raw: None,
            light_pct: None,
            dark: true,
            automatic: true,
            motion: None,
            motion_heading: "MPU6050",
            address: None,
            samples: 0,
            light_samples: 0,
        }
    }
}

struct LightFilter {
    values: [u16; LIGHT_AVERAGE_SAMPLES],
    next: usize,
    count: usize,
    sum: u32,
    last_tick: Option<u32>,
    candidate_since: Option<u32>,
}

impl LightFilter {
    const fn new() -> Self {
        Self {
            values: [0; LIGHT_AVERAGE_SAMPLES],
            next: 0,
            count: 0,
            sum: 0,
            last_tick: None,
            candidate_since: None,
        }
    }

    fn record(&mut self, now: u32, value: u16) -> u16 {
        // A scheduling or sensor gap interrupts the evidence of sustained
        // illumination. Start the filter and stability window afresh.
        if self
            .last_tick
            .is_some_and(|last| now.wrapping_sub(last) > MAX_LIGHT_GAP)
        {
            *self = Self::new();
        }
        self.last_tick = Some(now);
        self.sum -= u32::from(self.values[self.next]);
        self.values[self.next] = value;
        self.sum += u32::from(value);
        self.next = (self.next + 1) % LIGHT_AVERAGE_SAMPLES;
        self.count = (self.count + 1).min(LIGHT_AVERAGE_SAMPLES);
        (self.sum / self.count as u32) as u16
    }

    fn update_theme(&mut self, now: u32, average: u16, readings: &mut Readings) {
        let crosses = if readings.dark {
            average <= LIGHT_THRESHOLD_RAW
        } else {
            average >= DARK_THRESHOLD_RAW
        };
        if readings.automatic && crosses {
            let since = *self.candidate_since.get_or_insert(now);
            if now.wrapping_sub(since) >= STABLE_TICKS {
                readings.dark = !readings.dark;
                self.candidate_since = None;
            }
        } else {
            self.candidate_since = None;
        }
    }
}

struct State {
    readings: Readings,
    filter: LightFilter,
    unfiltered: Option<MotionSample>,
    storage_bus: Option<DeviceHandle>,
    stored: Result<Option<Record>, HalError>,
}

impl State {
    const fn new() -> Self {
        Self {
            readings: Readings::new(),
            filter: LightFilter::new(),
            unfiltered: None,
            storage_bus: None,
            stored: Ok(None),
        }
    }

    fn record_light(&mut self, now: u32, sample: Result<u16, HalError>) {
        match sample {
            Ok(value) if value <= ADC_MAX => {
                let average = self.filter.record(now, value);
                let percent = (u32::from(ADC_MAX - average) * 100 + u32::from(ADC_MAX) / 2)
                    / u32::from(ADC_MAX);
                self.readings.raw = Some(value);
                self.readings.light_pct = Some(percent as u8);
                self.readings.light_samples = self.readings.light_samples.wrapping_add(1);
                self.filter.update_theme(now, average, &mut self.readings);
            }
            _ => {
                self.readings.raw = None;
                self.readings.light_pct = None;
                self.filter = LightFilter::new();
                // Retain the last applied theme until reliable samples return.
            }
        }
    }

    fn record_motion(&mut self, sample: Result<MotionSample, HalError>) {
        match sample {
            Ok(value) => {
                self.readings.motion = Some(value);
                self.readings.address = Some(MPU_ADDRESS);
                self.readings.samples = self.readings.samples.wrapping_add(1);
            }
            Err(_) => {
                self.readings.motion = None;
                self.readings.address = None;
            }
        }
    }
}

/// Shared sensor readings and display policy. Snapshot access, policy changes
/// and the fixed-size filter update are serialized in the kernel's critical
/// section; hardware calls and formatting are always outside it.
pub struct Sensors {
    state: UnsafeCell<State>,
    processor: SyncCell<Processor>,
}

// State contains only owned data and no callbacks. All references to it
// are restricted to short kernel critical sections on the native ports.
unsafe impl Sync for Sensors {}

impl Sensors {
    pub const fn new() -> Self {
        Self {
            state: UnsafeCell::new(State::new()),
            processor: SyncCell::new(Processor::new()),
        }
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        port::with_critical_section(|| f(unsafe { &mut *self.state.get() }))
    }

    pub fn snapshot(&self) -> Readings {
        self.with_state(|state| state.readings)
    }

    fn record(
        &self,
        now: u32,
        light: Result<u16, HalError>,
        motion: Option<Result<MotionSample, HalError>>,
    ) {
        // Keep calibration and all six divisions outside the IRQ mask. Shell
        // commands only borrow the processor to copy status or change phase.
        let processed = motion.and_then(|sample| {
            self.processor.try_with(|p| {
                let output = match sample {
                    Ok(raw) => Ok(p.update(now, raw)),
                    Err(e) => {
                        p.interrupt();
                        Err(e)
                    }
                };
                (output, p.status().heading())
            })
        });
        self.with_state(|state| {
            state.record_light(now, light);
            if let Some((sample, heading)) = processed {
                state.unfiltered = motion.and_then(Result::ok);
                state.readings.motion_heading = heading;
                state.record_motion(sample);
            }
        });
    }

    fn restore(&self, bus: DeviceHandle) -> bool {
        let stored = storage::load(bus);
        if let Ok(Some(record)) = stored {
            self.processor.try_with(|p| p.restore(record));
        }
        self.with_state(|state| {
            state.storage_bus = Some(bus);
            state.stored = stored;
        });
        matches!(stored, Ok(_) | Err(HalError::ProtocolError))
    }

    // The Shell runs below the sensor task. Copying a status or requesting a
    // phase change cannot straddle a sensor release, even at a tick boundary.
    fn control<R>(&self, f: impl FnOnce(&mut Processor) -> R) -> Option<R> {
        port::with_critical_section(|| self.processor.try_with(f))
    }

    fn calibration(&self, args: &str, out: &mut dyn Write) -> core::fmt::Result {
        if matches!(args, "zero" | "six" | "cancel") {
            if args != "cancel" && self.snapshot().motion.is_none() {
                return writeln!(out, "mpu=offline");
            }
            let reply = self.control(|p| p.request(args)).unwrap_or("busy");
            return writeln!(out, "{reply}");
        }
        let Some(status) = self.control(|p| p.status()) else {
            return writeln!(out, "busy");
        };
        let (bus, stored) = self.with_state(|state| (state.storage_bus, state.stored));
        if args == "save" {
            let (Some(bus), Some(record)) = (bus, status.record) else {
                return writeln!(out, "complete six faces before saving");
            };
            if status.busy() {
                return writeln!(out, "calibration in progress");
            }
            // The low priority shell task waits between EEPROM bytes. All
            // sensor, display and key tasks run independently during the write.
            return match storage::save(bus, record) {
                Ok(()) => {
                    self.with_state(|s| s.stored = Ok(Some(record)));
                    writeln!(out, "store=saved")
                }
                Err(e) => writeln!(out, "store=error {e:?} (RAM unchanged)"),
            };
        }
        let store = match stored {
            Ok(Some(r)) if status.record == Some(r) => "saved",
            Ok(Some(r))
                if status
                    .record
                    .is_some_and(|v| v.negative == r.negative && v.positive == r.positive) =>
            {
                "accel"
            }
            _ if status.record.is_some() => "ram",
            Ok(_) => "empty",
            Err(_) => "error",
        };
        write!(
            out,
            "gyro={} accel={} faces={}/6 mask=0x{:02x} face={} stable={} filter=kalman store={}",
            status.gyro(),
            status.accel(),
            status.mask.count_ones(),
            status.mask,
            status.current,
            status.stable,
            store
        )?;
        if let Some([x, y, z]) = status.bias {
            write!(out, " bias_mdps={x},{y},{z}")?;
        }
        if let Some(r) = status.record {
            let [x, y, z] = r.negative;
            write!(out, " neg_mg={x},{y},{z}")?;
            let [x, y, z] = r.positive;
            write!(out, " pos_mg={x},{y},{z}")?;
        }
        writeln!(out)
    }

    fn raw(&self, out: &mut dyn Write) -> core::fmt::Result {
        // Raw and processed channels must refer to exactly the same burst.
        let (raw, processed, count) =
            self.with_state(|s| (s.unfiltered, s.readings.motion, s.readings.samples));
        let (Some(raw), Some(processed)) = (raw, processed) else {
            return writeln!(out, "mpu=offline");
        };
        write!(out, "samples={count}")?;
        for (name, [x, y, z]) in [
            ("raw_mg", raw.accel_mg),
            ("raw_mdps", raw.gyro_mdps),
            ("accel_mg", processed.accel_mg),
            ("gyro_mdps", processed.gyro_mdps),
        ] {
            write!(out, " {name}={x},{y},{z}")?;
        }
        writeln!(out, " temp_centi_c={}", raw.temp_centi_c)
    }

    pub(crate) fn set_theme(&self, forced_dark: Option<bool>) -> Readings {
        self.with_state(|state| {
            let automatic = forced_dark.is_none();
            let dark = forced_dark.unwrap_or(state.readings.dark);
            if state.readings.automatic != automatic || state.readings.dark != dark {
                state.filter.candidate_since = None;
            }
            state.readings.automatic = automatic;
            state.readings.dark = dark;
            state.readings
        })
    }

    pub fn command(&self, args: &str, out: &mut dyn Write) {
        let readings = match args.trim() {
            "" | "status" => self.snapshot(),
            "raw" => {
                let _ = self.raw(out);
                return;
            }
            arg @ ("cal" | "zero" | "six" | "cancel" | "save") => {
                let _ = self.calibration(arg, out);
                return;
            }
            "auto" => self.set_theme(None),
            "dark" => self.set_theme(Some(true)),
            "light" => self.set_theme(Some(false)),
            _ => {
                let _ = writeln!(
                    out,
                    "Usage: sensors [status|raw|cal|zero|six|cancel|save|auto|dark|light]"
                );
                return;
            }
        };
        let _ = print_readings(out, readings);
    }
}

impl Default for Sensors {
    fn default() -> Self {
        Self::new()
    }
}

struct Field<T>(Option<T>);

impl<T: core::fmt::Display> core::fmt::Display for Field<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match &self.0 {
            Some(value) => core::fmt::Display::fmt(value, f),
            None => f.write_str("none"),
        }
    }
}

fn print_readings(out: &mut dyn Write, r: Readings) -> core::fmt::Result {
    let presence = |online| if online { "online" } else { "offline" };
    write!(
        out,
        "mode={} theme={} light={} raw={} light_pct={} mpu={} address=",
        if r.automatic { "auto" } else { "manual" },
        if r.dark { "dark" } else { "light" },
        presence(r.raw.is_some()),
        Field(r.raw),
        Field(r.light_pct),
        presence(r.motion.is_some()),
    )?;
    match (r.address, r.motion) {
        (Some(address), Some(motion)) => write!(
            out,
            "0x{:02x} accel_mg={},{},{} gyro_mdps={},{},{} temp_centi_c={}",
            address,
            motion.accel_mg[0],
            motion.accel_mg[1],
            motion.accel_mg[2],
            motion.gyro_mdps[0],
            motion.gyro_mdps[1],
            motion.gyro_mdps[2],
            motion.temp_centi_c,
        )?,
        _ => out.write_str("none accel_mg=none gyro_mdps=none temp_centi_c=none")?,
    }
    writeln!(
        out,
        " samples={} light_samples={}",
        r.samples, r.light_samples
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MotionAction {
    Initialize,
    Sample,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MotionPhase {
    Initialize,
    Settling(u32),
    Sample,
    Retry(u32),
}

impl MotionPhase {
    fn action(self, now: u32) -> Option<MotionAction> {
        match self {
            Self::Initialize => Some(MotionAction::Initialize),
            Self::Retry(since) if now.wrapping_sub(since) >= RETRY_TICKS => {
                Some(MotionAction::Initialize)
            }
            Self::Settling(since) if now.wrapping_sub(since) >= SETTLE_TICKS => {
                Some(MotionAction::Sample)
            }
            Self::Sample => Some(MotionAction::Sample),
            _ => None,
        }
    }

    // Completion time, rather than dispatch time, starts the settle/retry
    // interval. Acquisition contention has not called the sensor driver and
    // can be retried at the next normal release without reinitialization.
    fn complete(
        &mut self,
        completed: u32,
        dispatched: bool,
        result: Result<Option<MotionSample>, HalError>,
    ) -> Option<Result<MotionSample, HalError>> {
        match result {
            Ok(None) => {
                *self = Self::Settling(completed);
                None
            }
            Ok(Some(sample)) => {
                *self = Self::Sample;
                Some(Ok(sample))
            }
            Err(error) => {
                if dispatched || !matches!(error, HalError::Busy | HalError::Timeout) {
                    *self = Self::Retry(completed);
                }
                Some(Err(error))
            }
        }
    }
}

struct Worker<L> {
    light: L,
    mpu: Mpu6050,
    phase: MotionPhase,
    restore_attempts: u8,
}

impl<L: Light> Worker<L> {
    fn motion(&mut self, now: u32, bus: DeviceHandle) -> Option<Result<MotionSample, HalError>> {
        let action = self.phase.action(now)?;
        let options = IoOptions::new(Owner::BOARD, Timeout::from_ms(10));
        let mut dispatched = false;
        let result = device::with_i2c_request(bus, options, |i2c| {
            dispatched = true;
            match action {
                MotionAction::Initialize => self.mpu.initialize(i2c).map(|()| None),
                MotionAction::Sample => self.mpu.sample(i2c).map(Some),
            }
        });
        // The driver returns before this point, releasing the I²C lease.
        self.phase.complete(tick_count(), dispatched, result)
    }
}

pub struct SensorTask<L> {
    sensors: &'static Sensors,
    worker: SyncCell<Worker<L>>,
    bus: DeviceHandle,
    heartbeat: Option<watchdog::Client>,
}

impl<L: Light> SensorTask<L> {
    pub fn new(
        sensors: &'static Sensors,
        light: L,
        bus: DeviceHandle,
        heartbeat: Option<watchdog::Client>,
    ) -> Self {
        Self {
            sensors,
            worker: SyncCell::new(Worker {
                light,
                mpu: Mpu6050::new(MPU_ADDRESS),
                phase: MotionPhase::Initialize,
                restore_attempts: 3,
            }),
            bus,
            heartbeat,
        }
    }
}

impl<L: Light> PeriodicTask for SensorTask<L> {
    const NAME: &'static str = "panel_sense";
    const PRIORITY: u8 = 4;
    const PERIOD_TICKS: u32 = PERIOD_TICKS;

    fn step(&self, now: u32) {
        self.worker.try_with(|worker| {
            // Retry a transient EEPROM NACK on the next two releases, while
            // the MPU wakes. No late load may replace a user's calibration.
            if worker.restore_attempts != 0 {
                worker.restore_attempts -= 1;
                if self.sensors.restore(self.bus) {
                    worker.restore_attempts = 0;
                }
            }
            let light = worker.light.read_raw();
            let motion = worker.motion(now, self.bus);
            self.sensors.record(now, light, motion);
            if let Some(client) = &self.heartbeat {
                client.pulse();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use self::std::boxed::Box;
    use self::std::string::String;
    use super::*;
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use gienah_os_core::{
        hal::I2cBus,
        resource::{self, Resource},
    };

    const MOTION: MotionSample = MotionSample {
        accel_mg: [1, -2, 1000],
        gyro_mdps: [3, 4, -5],
        temp_centi_c: 3653,
    };

    fn command(sensors: &Sensors, args: &str) -> String {
        let mut out = String::new();
        sensors.command(args, &mut out);
        out
    }

    fn light(sensors: &Sensors, now: u32, raw: u16) {
        sensors.record(now, Ok(raw), None);
    }

    #[test]
    fn starts_dark_and_reports_real_samples_and_relative_light() {
        let sensors = Sensors::new();
        assert!(sensors.snapshot().dark);
        assert!(sensors.snapshot().automatic);
        assert_eq!(
            command(&sensors, "status"),
            "mode=auto theme=dark light=offline raw=none light_pct=none mpu=offline address=none accel_mg=none gyro_mdps=none temp_centi_c=none samples=0 light_samples=0\n"
        );
        sensors.record(0, Ok(0), Some(Ok(MOTION)));
        let r = sensors.snapshot();
        assert_eq!(r.raw, Some(0));
        assert_eq!(r.light_pct, Some(100));
        assert_eq!(r.motion, Some(MOTION));
        assert_eq!(r.address, Some(0x68));
        assert!(r.dark); // first bright sample has not qualified
        assert_eq!(
            command(&sensors, ""),
            "mode=auto theme=dark light=online raw=0 light_pct=100 mpu=online address=0x68 accel_mg=1,-2,1000 gyro_mdps=3,4,-5 temp_centi_c=3653 samples=1 light_samples=1\n"
        );
        light(&sensors, 50, 4095);
        assert_eq!(sensors.snapshot().raw, Some(4095));
        assert_eq!(sensors.snapshot().light_pct, Some(50));
    }

    #[test]
    fn automatic_theme_requires_smoothed_hysteresis_and_sustained_light() {
        let sensors = Sensors::new();
        for now in (0..300).step_by(50) {
            light(&sensors, now, LIGHT_THRESHOLD_RAW);
            assert!(sensors.snapshot().dark);
        }
        light(&sensors, 300, LIGHT_THRESHOLD_RAW);
        assert!(!sensors.snapshot().dark);
        // Mid-band light and one dark spike cannot switch the theme.
        for now in (350..=700).step_by(50) {
            light(&sensors, now, 2200);
        }
        light(&sensors, 750, 4095);
        for now in (800..=1200).step_by(50) {
            light(&sensors, now, 2200);
            assert!(!sensors.snapshot().dark);
        }
        // Four rolling samples flush the hysteresis band; the 300 ms
        // stability window begins with the first fully dark average.
        for now in (1250..1700).step_by(50) {
            light(&sensors, now, DARK_THRESHOLD_RAW);
            assert!(!sensors.snapshot().dark);
        }
        light(&sensors, 1700, DARK_THRESHOLD_RAW);
        assert!(sensors.snapshot().dark);
    }

    #[test]
    fn manual_theme_is_independent_of_light_and_auto_resumes_stability_window() {
        let sensors = Sensors::new();
        let text = command(&sensors, "light");
        assert!(text.starts_with("mode=manual theme=light"));
        for now in (0..=600).step_by(50) {
            light(&sensors, now, 4095);
            assert!(!sensors.snapshot().dark);
        }
        assert_eq!(sensors.snapshot().light_samples, 13);
        assert_eq!(sensors.snapshot().light_pct, Some(0));
        assert!(command(&sensors, "auto").starts_with("mode=auto theme=light"));
        for now in (650..950).step_by(50) {
            light(&sensors, now, 4095);
            assert!(!sensors.snapshot().dark);
        }
        light(&sensors, 950, 4095);
        assert!(sensors.snapshot().dark);
        assert!(command(&sensors, "dark").starts_with("mode=manual theme=dark"));
        assert!(command(&sensors, "other").starts_with("Usage:"));
        assert!(!sensors.snapshot().automatic);
    }

    #[test]
    fn failure_clears_fields_but_preserves_theme_and_success_counters() {
        let sensors = Sensors::new();
        command(&sensors, "light");
        sensors.record(0, Ok(4095), Some(Ok(MOTION)));
        sensors.record(50, Err(HalError::Timeout), Some(Err(HalError::BusNack)));
        let r = sensors.snapshot();
        assert_eq!(
            (r.raw, r.light_pct, r.motion, r.address),
            (None, None, None, None)
        );
        assert_eq!((r.samples, r.light_samples), (1, 1));
        assert!(!r.dark);
        light(&sensors, 100, u16::MAX);
        assert_eq!(sensors.snapshot().raw, None);
        sensors.record(150, Ok(1000), Some(Ok(MOTION)));
        assert_eq!(sensors.snapshot().samples, 2);
        assert_eq!(sensors.snapshot().light_samples, 2);
    }

    #[test]
    fn gaps_and_disconnect_restart_stable_light_across_tick_wrap() {
        let sensors = Sensors::new();
        let start = u32::MAX - 100;
        for elapsed in (0..=100).step_by(50) {
            light(&sensors, start.wrapping_add(elapsed), 0);
        }
        // Long gap is not proof of continuous bright light.
        light(&sensors, 500, 0);
        assert!(sensors.snapshot().dark);
        for now in (550..=750).step_by(50) {
            light(&sensors, now, 0);
        }
        sensors.record(800, Err(HalError::BusNack), None);
        assert!(sensors.snapshot().dark);
        for now in (850..1150).step_by(50) {
            light(&sensors, now, 0);
            assert!(sensors.snapshot().dark);
        }
        light(&sensors, 1150, 0);
        assert!(!sensors.snapshot().dark);

        let wrapping = Sensors::new();
        for elapsed in (0..300).step_by(50) {
            light(&wrapping, start.wrapping_add(elapsed), 0);
            assert!(wrapping.snapshot().dark);
        }
        light(&wrapping, start.wrapping_add(300), 0);
        assert!(!wrapping.snapshot().dark);
    }

    #[test]
    fn motion_settling_and_retries_use_completion_ticks_and_handle_wrap() {
        let mut phase = MotionPhase::Initialize;
        let now = u32::MAX - 20;
        assert_eq!(phase.action(now), Some(MotionAction::Initialize));
        assert_eq!(phase.complete(now, true, Ok(None)), None);
        assert_eq!(phase.action(now.wrapping_add(99)), None);
        assert_eq!(
            phase.action(now.wrapping_add(100)),
            Some(MotionAction::Sample)
        );
        assert_eq!(phase.complete(90, true, Ok(Some(MOTION))), Some(Ok(MOTION)));
        assert_eq!(phase.action(140), Some(MotionAction::Sample));

        // A lock timeout or busy before driver dispatch does not invalidate
        // its verified configuration. Actual I/O failures do require init.
        for error in [HalError::Busy, HalError::Timeout] {
            assert_eq!(phase.complete(145, false, Err(error)), Some(Err(error)));
            assert_eq!(phase.action(150), Some(MotionAction::Sample));
        }
        assert_eq!(
            phase.complete(155, true, Err(HalError::BusNack)),
            Some(Err(HalError::BusNack))
        );
        assert_eq!(phase.action(1154), None);
        assert_eq!(phase.action(1155), Some(MotionAction::Initialize));
        assert_eq!(phase.complete(1160, true, Ok(None)), None);
        assert_eq!(phase.action(1259), None);
        assert_eq!(phase.action(1260), Some(MotionAction::Sample));
    }

    #[test]
    fn shell_distinguishes_raw_filtered_and_offline_motion() {
        let sensors = Sensors::new();
        assert_eq!(command(&sensors, "zero"), "mpu=offline\n");
        assert_eq!(command(&sensors, "raw"), "mpu=offline\n");
        for i in 0..60 {
            sensors.record(i * PERIOD_TICKS, Ok(1200), Some(Ok(MOTION)));
        }
        assert!(command(&sensors, "cal").contains("gyro=ready accel=raw"));
        let raw = command(&sensors, "raw");
        assert!(raw.contains("samples=60 raw_mg=1,-2,1000 raw_mdps=3,4,-5"));
        assert!(raw.contains("accel_mg=1,-2,1000 gyro_mdps=0,0,0"));
        assert_eq!(command(&sensors, "six"), "six started\n");
        assert!(command(&sensors, "save").contains("complete six faces"));
        sensors.record(3000, Ok(1200), Some(Ok(MOTION)));
        assert_eq!(sensors.snapshot().motion_heading, "CAL 0/6");
        assert!(command(&sensors, "cancel").contains("cancelled"));
        sensors.record(3050, Ok(1200), Some(Err(HalError::BusNack)));
        assert_eq!(command(&sensors, "raw"), "mpu=offline\n");
        assert_eq!(sensors.snapshot().motion, None);
    }

    #[test]
    fn worker_uses_the_reserved_board_address_and_publishes_real_burst_samples() {
        struct FakeLight;
        impl Light for FakeLight {
            fn read_raw(&mut self) -> Result<u16, HalError> {
                assert!(port::interrupts_enabled());
                Ok(1024)
            }
        }

        struct Counters {
            online: AtomicBool,
            calls: AtomicU32,
            bursts: AtomicU32,
            eeprom_reads: AtomicU32,
        }
        struct MockBus {
            counters: &'static Counters,
            registers: [u8; 128],
        }
        impl MockBus {
            fn call(&self, address: u8) -> Result<(), HalError> {
                assert!(port::interrupts_enabled());
                assert_eq!(address, 0x68);
                self.counters.calls.fetch_add(1, Ordering::Relaxed);
                if self.counters.online.load(Ordering::Relaxed) {
                    Ok(())
                } else {
                    Err(HalError::BusNack)
                }
            }
        }
        impl I2cBus for MockBus {
            fn write(&mut self, address: u8, data: &[u8]) -> Result<(), HalError> {
                self.call(address)?;
                assert_eq!(data.len(), 2);
                self.registers[data[0] as usize] = data[1];
                Ok(())
            }

            fn read(&mut self, _: u8, _: &mut [u8]) -> Result<(), HalError> {
                panic!("MPU6050 accesses require a register address")
            }

            fn write_read(
                &mut self,
                address: u8,
                wr: &[u8],
                rd: &mut [u8],
            ) -> Result<(), HalError> {
                if address == 0x50 {
                    assert!(port::interrupts_enabled());
                    if self.counters.eeprom_reads.fetch_add(1, Ordering::Relaxed) < 2 {
                        return Err(HalError::BusNack);
                    }
                    rd.fill(0xff);
                    return Ok(());
                }
                self.call(address)?;
                assert_eq!(wr.len(), 1);
                if rd.len() > 1 {
                    assert_eq!((wr[0], rd.len()), (0x3b, 14));
                    self.counters.bursts.fetch_add(1, Ordering::Relaxed);
                }
                let start = wr[0] as usize;
                rd.copy_from_slice(&self.registers[start..start + rd.len()]);
                Ok(())
            }
        }

        let counters = Box::leak(Box::new(Counters {
            online: AtomicBool::new(true),
            calls: AtomicU32::new(0),
            bursts: AtomicU32::new(0),
            eeprom_reads: AtomicU32::new(0),
        }));
        let mut registers = [0; 128];
        registers[0x75] = 0x68;
        registers[0x3f] = 0x40; // +1 g on Z at the configured range
        let bus = Box::leak(Box::new(MockBus {
            counters,
            registers,
        }));
        let handle = device::register_i2c_named("panel-test-i2c", "mock-mpu", bus).unwrap();
        let address = Resource::I2cAddress {
            bus: handle,
            addr7: 0x68,
        };
        resource::reserve(address, Owner::BOARD).unwrap();

        let sensors = Box::leak(Box::new(Sensors::new()));
        let task = SensorTask::new(sensors, FakeLight, handle, None);
        let start = tick_count();
        task.step(start);
        let calls = counters.calls.load(Ordering::Relaxed);
        assert!(calls > 0);
        assert_eq!(sensors.snapshot().samples, 0);
        // We can reacquire the bus while the MPU/PLL settles; the worker
        // performs no MPU transactions before the next eligible sample.
        assert!(command(sensors, "cal").contains("store=error"));
        device::with_i2c_request(
            handle,
            IoOptions::new(Owner::GENERAL, Timeout::Immediate),
            |_| Ok(()),
        )
        .unwrap();
        task.step(start.wrapping_add(50));
        assert_eq!(counters.calls.load(Ordering::Relaxed), calls);
        task.step(start.wrapping_add(100));
        assert_eq!(counters.bursts.load(Ordering::Relaxed), 1);
        // NACK twice, then read both blank slots before the first sample.
        assert_eq!(counters.eeprom_reads.load(Ordering::Relaxed), 4);
        assert!(command(sensors, "cal").contains("store=empty"));
        let r = sensors.snapshot();
        assert_eq!(r.motion.unwrap().accel_mg, [0, 0, 1000]);
        assert_eq!(r.address, Some(0x68));
        assert_eq!(r.samples, 1);
        assert_eq!(r.raw, Some(1024));
        assert_eq!(r.light_samples, 3);

        counters.online.store(false, Ordering::Relaxed);
        task.step(start.wrapping_add(150));
        let r = sensors.snapshot();
        assert_eq!((r.motion, r.address, r.samples), (None, None, 1));
        assert_eq!(r.light_samples, 4);

        resource::release_reservation(address, Owner::BOARD).unwrap();
        device::detach(handle, Timeout::Immediate).unwrap();
    }
}
