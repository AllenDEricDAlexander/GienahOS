//! YB-BST01 board setup and periodic task wiring.

use crate::motor::{self, Encoders, MotorPair};
use crate::{dmp, imu_feed::ImuFeed, phase};
use core::cell::RefCell;
use cortex_m::interrupt;
use cortex_m::{peripheral::DWT, singleton};
use gienah_balance::{stock::DmpPacket, Controller, Flight, Sample};
use gienah_hal::{ActiveLowLed, Led};
use gienah_os::{
    periodic::PeriodicSchedule,
    prelude::*,
    resource::{self, Owner, Resource},
};
use gienah_stm32f1_hal::{
    stm32f1xx_hal::pac, BufferedUart3, GpioPort, SoftI2cPb8Pb9, Stm32Adc1, Stm32Clock,
    Stm32GpioPin, Stm32Uart1,
};

const CONTROL_PERIOD_MS: u32 = 5;
const CONTROL_PRIORITY: u8 = 15;
const CONTROL_STACK: usize = 4096;
const IMU_STACK: usize = 2048;
const CONTROL_BUDGET_MS: u32 = 4;
static FEED: interrupt::Mutex<RefCell<ImuFeed>> = interrupt::Mutex::new(RefCell::new(
    ImuFeed::new_recoverable(crate::imu_feed::HARDWARE_TIMEOUT_MS),
));
const DMP_IMAGE: &[u8; 3062] = include_bytes!(concat!(env!("OUT_DIR"), "/dmp-0327.bin"));
const WATCHDOG_BUDGET_MS: u32 = 50;

enum SamplePoll {
    Empty,
    Packet(DmpPacket),
    Recovered,
}

struct Sensor {
    bus: Option<SoftI2cPb8Pb9>,
    bias: dmp::BiasCalibration,
    errors: u8,
    recovery_epochs: u8,
}

impl Sensor {
    // A cold DMP load takes much longer than a control period. Perform it
    // once with PWM disabled before subscribing the watchdog. The FIFO is
    // empty at enable, so hand off a verified first frame, not a fake level
    // sample or a long post-enable delay that could fill the FIFO.
    fn start(mut bus: Option<SoftI2cPb8Pb9>, hz: u32) -> Self {
        // The 1 kHz bias test fills a finite FIFO for 50 ms. Measure wall
        // cycles instead of estimating a software loop's branch penalties.
        let delay = |ms| {
            let begin = DWT::cycle_count();
            let cycles = (hz / 1000) * ms;
            for _ in 0..cycles {
                if DWT::cycle_count().wrapping_sub(begin) >= cycles {
                    return;
                }
            }
        };
        let mut bias = dmp::BiasCalibration::None;
        let online = bus.as_mut().and_then(|bus| {
            bus.recover_bus().ok()?;
            // Flipping the mechanical battery switch often rocks the chassis
            // for the first ~0.3-0.8 s. Retry only on motion/gyro-range
            // rejection so we wait until the hand steadies rather than
            // baking switch-flip angular velocity into D_EXT_GYRO_BIAS.
            let mut attempt = 0u8;
            let diag = loop {
                let d = dmp::initialize_upright_with_diagnostics(bus, DMP_IMAGE, delay).ok()?;
                attempt += 1;
                if attempt >= 4
                    || d.bias != dmp::BiasCalibration::None
                    || !matches!(
                        d.reason,
                        dmp::BiasReason::Motion
                            | dmp::BiasReason::GyroRange
                            | dmp::BiasReason::RestoreMotion
                            | dmp::BiasReason::RestoreGyroRange
                    )
                {
                    break d;
                }
                delay(40);
            };
            bias = diag.bias;
            kinfo!(
                "DMP stage={} reason={} FIFO={}/{} failAG={}/{}",
                diag.stage.code(),
                diag.reason.code(),
                diag.regular.map_or(0, |v| v.fifo_bytes),
                diag.stimulated.map_or(0, |v| v.fifo_bytes),
                diag.accel_failed,
                diag.gyro_failed
            );
            // Verify the stream before reporting it online. Keep the serial
            // console outside both real-time tasks. Its blocking output takes
            // several ms, so catch a NEW packet after the last log line.
            let mut read = || {
                for _ in 0..100 {
                    let stamp = DWT::cycle_count();
                    if let Some(data) = dmp::read_packet(bus).ok()? {
                        return Some((stamp, DmpPacket::decode(&data)?));
                    }
                    delay(1);
                }
                None
            };
            let _ = read()?;
            if let Some(raw) = diag.regular.filter(|s| s.gravity_bad_count != 0) {
                kinfo!(
                    "DMP gravity2={}/{} bad={} first={} last={}",
                    raw.gravity_min_sq,
                    raw.gravity_max_sq,
                    raw.gravity_bad_count,
                    raw.gravity_first_bad.unwrap_or(255),
                    raw.gravity_last_bad.unwrap_or(255)
                );
                let _ = read()?;
            }
            kinfo!(
                "Initial IMU online=true | DMP bias={} | gyro={}",
                bias == dmp::BiasCalibration::Both,
                bias != dmp::BiasCalibration::None
            );
            let (stamp, first) = read()?;
            // Account for ~1.5 ms software I2C read + quaternion decode and
            // ~2.7 ms IWDG startup before SVC so 100 Hz DMP packets arrive at
            // ~2.4 ms, 12.4 ms, ... and publish at ~4.1 ms (~0.9 ms before each
            // 5 ms control_task release) with ~2.6 ms sample freshness.
            delay(4);
            interrupt::free(|cs| FEED.borrow(cs).borrow_mut().publish(0, stamp, first));
            bus.set_preemption_budget_us(CONTROL_BUDGET_MS * 1000);
            Some(())
        });
        if online.is_none() {
            bus = None;
            interrupt::free(|cs| FEED.borrow(cs).borrow_mut().fail());
            kinfo!("Initial IMU online=false | no live DMP stream");
        }
        Self {
            bus,
            bias,
            errors: 0,
            recovery_epochs: 0,
        }
    }

    fn sample(&mut self) -> SamplePoll {
        let Some(bus) = self.bus.as_mut() else {
            return SamplePoll::Empty;
        };
        match dmp::read_latest_packet(bus) {
            Ok(None) => return SamplePoll::Empty,
            Ok(Some(bytes)) => {
                if let Some(packet) = DmpPacket::decode(&bytes) {
                    self.errors = 0;
                    self.recovery_epochs = 0;
                    return SamplePoll::Packet(packet);
                }
            }
            Err(_) => {}
        }
        // Recover from transient motor-EMI bus glitches or misaligned FIFO
        // packets across bounded backoff epochs before latching off. ImuFeed
        // enforces the freshness deadline independently while recovering.
        self.errors = self.errors.saturating_add(1);
        if self.errors >= 16 {
            self.errors = 0;
            self.recovery_epochs = self.recovery_epochs.saturating_add(1);
            if self.recovery_epochs >= 3 {
                self.bus = None;
                return SamplePoll::Empty;
            }
        }
        let _ = bus.recover_bus();
        let _ = dmp::reset_fifo(bus);
        SamplePoll::Recovered
    }
}

struct Runtime {
    controller: Controller,
    flight: &'static mut Flight,
    indicator: ActiveLowLed<Stm32GpioPin>,
    motor: MotorPair,
    encoders: Encoders,
    adc: Stm32Adc1,
    bluetooth: BufferedUart3,
    clock_ok: bool,
    watchdog_ok: bool,
    watchdog: gienah_os::watchdog::Client,
    cycles_per_ms: u32,
    previous_overrun: bool,
    previous_tick: Option<u32>,
    observing: bool,
    pending_phase: Option<[u8; 24]>,
}

impl Runtime {
    fn step(&mut self, now: u32) {
        let began = DWT::cycle_count();
        let (packet, imu_ok) = interrupt::free(|cs| {
            FEED.borrow(cs)
                .borrow_mut()
                .take(now, began, self.cycles_per_ms)
        });
        // Schematic R10=10k / R11=3.3k on PA0, ADC12 with Vref=3.3V:
        // 4095 counts corresponds to 13.300 V at the battery terminals.
        // Take the median of 3 rapid conversions to reject 72 kHz TB6612
        // H-bridge switching and motor brush commutation spikes on PA0.
        let raw_adc = match (
            self.adc.read_raw(0),
            self.adc.read_raw(0),
            self.adc.read_raw(0),
        ) {
            (Ok(a), Ok(b), Ok(c)) => a.max(b).min(c).max(a.min(b)),
            (Ok(a), _, _) | (_, Ok(a), _) | (_, _, Ok(a)) => a,
            _ => 0,
        };
        let battery_mv = ((u32::from(raw_adc) * 13_300 + 2047) / 4095) as u16;
        let mut rx = [0; 32];
        let (received, link_error) = self.bluetooth.take_rx(&mut rx);
        let interval_ok = self
            .previous_tick
            .replace(now)
            .map(|prev| matches!(now.wrapping_sub(prev), 4..=6))
            .unwrap_or(true);

        let elapsed = || DWT::cycle_count().wrapping_sub(began);
        let within_budget = || elapsed() < self.cycles_per_ms * CONTROL_BUDGET_MS;
        let timing_ok = self.clock_ok
            && self.watchdog_ok
            && interval_ok
            && DWT::cycle_counter_enabled()
            && !self.previous_overrun
            && !motor::tripped()
            && within_budget();

        let sample = Sample {
            now_ms: now,
            accel_mg: [0; 3], // step_dmp supplies the measured values
            gyro_mdps: [0; 3],
            encoders: self.encoders.counts(),
            battery_mv,
            imu_ok,
            timing_ok,
            link_error,
        };
        if self.observing {
            self.controller.sample_phase(now, phase::snapshot());
        }
        let output = self
            .controller
            .step_smooth_dmp(sample, packet, &rx[..received]);
        if !self.observing {
            if let Some(index) = self.controller.phase_target() {
                phase::start(index);
                self.observing = true;
            }
        }
        // Enforce the deadline again after the application executes. If a
        // step consumes too much CPU, no stale output can reach the bridge.
        // Notify the controller of the overrun on the next release.
        let overrun = !within_budget() || !interval_ok;
        self.previous_overrun = overrun;
        // Controller already revoked remote input on RX errors. An optional
        // UART must not blank an otherwise valid autonomous correction.
        let allowed = self.clock_ok
            && self.watchdog_ok
            && timing_ok
            && !overrun
            && !motor::tripped()
            && imu_ok
            && battery_mv != 0;
        let motors = if allowed { output.motors } else { [0, 0] };
        let applied = if allowed && self.controller.balancing() {
            self.motor.apply_balance(motors)
        } else {
            self.motor.apply(motors)
        };
        if !applied {
            self.previous_overrun = true;
        }
        let mut diagnostic = None;
        if self.controller.checking_jog() {
            let matched = applied && motors == output.motors && self.motor.check_jog_pins(motors);
            if !matched {
                // Never re-arm or prolong a pulse to obtain a measurement.
                // If even the stopped state cannot be verified, latch off.
                if !self.motor.apply([0; 2]) || !self.motor.check_jog_pins([0; 2]) {
                    motor::emergency_stop();
                }
            }
            diagnostic = self.controller.observe_jog(sample, matched);
        }
        self.flight
            .observe(&self.controller, now, if applied { motors } else { [0; 2] });
        if self.controller.status_led(now) {
            self.indicator.turn_on();
        } else {
            self.indicator.turn_off();
        }
        let telemetry_sent = if let Some(frame) = output.telemetry {
            // A frame that does not fit is dropped whole. The transport
            // must not block the control task even on a busy connection.
            self.bluetooth.try_send_frame(&frame)
        } else {
            false
        };
        let had_diagnostic = diagnostic.is_some();
        if let Some(frame) = diagnostic {
            if self.observing {
                let counts = phase::stop();
                self.observing = false;
                self.pending_phase = Some(counts.report(&frame));
            }
            // Normal telemetry gets priority. Both fit in the 64-byte TX ring.
            let _ = self.bluetooth.try_send_frame(&frame);
        }
        // If the first report and a 40-byte telemetry frame coincided,
        // wait until enough bytes have drained. Never block the control task.
        if let Some(frame) = &self.pending_phase {
            if self.bluetooth.try_send_frame(frame) {
                self.pending_phase = None;
            }
        }
        if output.telemetry.is_some() {
            // 40 B telemetry plus exactly one 24 B extension per slot.
            if let Some(frame) = self.flight.next_report(&mut self.controller) {
                // Only append to a newly enqueued normal telemetry frame,
                // giving the existing one-wheel diagnostic reports priority.
                if telemetry_sent && !had_diagnostic && self.pending_phase.is_none() {
                    let _ = self.bluetooth.try_send_frame(&frame);
                }
            }
        }
        // Include diagnostics and UART queue work in the task budget as
        // well. A slow tail must not leave the just-written bridge active.
        if !within_budget() {
            self.previous_overrun = true;
            if !self.motor.apply([0; 2]) {
                motor::emergency_stop();
            }
        }
    }
}

fn reserve_hardware() -> Result<(), HalError> {
    let motor_owner = Owner::new(256).ok_or(HalError::InvalidChannel)?;
    let sensor_owner = Owner::new(257).ok_or(HalError::InvalidChannel)?;
    let link_owner = Owner::new(258).ok_or(HalError::InvalidChannel)?;
    for pin in [2, 3, 6, 7, 22, 23, 28, 29, 30, 31] {
        resource::reserve_pin(pin, motor_owner)?;
    }
    for timer in [1, 2, 3, 4] {
        resource::reserve(Resource::Timer(timer), motor_owner)?;
    }
    resource::reserve(Resource::Irq(pac::Interrupt::TIM1_UP as u8), motor_owner)?;
    resource::reserve(Resource::Irq(pac::Interrupt::EXTI9_5 as u8), motor_owner)?;
    for pin in [24, 25] {
        resource::reserve_pin(pin, sensor_owner)?;
    }
    for pin in [26, 27] {
        resource::reserve_pin(pin, link_owner)?;
    }
    resource::reserve(Resource::Irq(pac::Interrupt::USART3 as u8), link_owner)?;
    resource::reserve_pin(0, Owner::ADC)?;
    resource::reserve_pin(45, Owner::LED)?; // PC13 on the STM32 module
    for pin in [9, 10] {
        resource::reserve_pin(pin, Owner::CONSOLE)?;
    }
    Ok(())
}

#[cfg(feature = "watchdog")]
fn watchdog_feed() {
    let mut watchdog = gienah_stm32f1_hal::Stm32Iwdg;
    watchdog.feed();
}

// Like the 0327 foreground MPU6050_Pose loop, this producer can be
// preempted by control at any point except the short atomic handoff.
// NEVER mask interrupts across a bus transfer or quaternion calculation.
fn imu_task(arg: *mut ()) {
    // SAFETY: the lower-priority task has exclusive ownership of this
    // statically allocated I2C master and DMP stream after scheduler start.
    let sensor = unsafe { &mut *arg.cast::<Sensor>() };
    // Sensor::start published a fresh 100 Hz packet right before scheduler
    // startup. Adaptively phase-lock wakeup just ahead of the 10 ms FIFO edge:
    // step 1 ms earlier (`sleep_ms = 7`) whenever a packet was already queued
    // on wakeup (`window_polls == 0`), hold `sleep_ms = 8` once locked across
    // up to 12 short sub-tick polls (~1.7 ms), and yield via delay_ticks(1)
    // beyond the capture window so Priority-0 Idle always feeds the IWDG.
    let mut window_polls: u8 = 0;
    delay_ticks(2);
    loop {
        let tick = tick_count();
        let began = DWT::cycle_count();
        match sensor.sample() {
            SamplePoll::Packet(frame) => {
                interrupt::free(|cs| FEED.borrow(cs).borrow_mut().publish(tick, began, frame));
                let sleep_ms = if window_polls == 0 { 7 } else { 8 };
                window_polls = 0;
                delay_ticks(sleep_ms);
                continue;
            }
            SamplePoll::Recovered => {
                window_polls = 12;
                delay_ticks(2);
                continue;
            }
            SamplePoll::Empty => {}
        }
        if sensor.bus.is_none() {
            interrupt::free(|cs| FEED.borrow(cs).borrow_mut().fail());
            loop {
                delay_ticks(1000);
            }
        }
        window_polls = window_polls.saturating_add(1);
        if window_polls <= 12 {
            let wait_start = DWT::cycle_count();
            while DWT::cycle_count().wrapping_sub(wait_start) < 3_600 {}
        } else {
            delay_ticks(1);
        }
    }
}

fn control_task(arg: *mut ()) {
    // SAFETY: main moved a single statically allocated Runtime into this
    // task and will never access that object again. No ISR touches it.
    let runtime = unsafe { &mut *arg.cast::<Runtime>() };
    let mut schedule = PeriodicSchedule::new(CONTROL_PERIOD_MS).expect("control schedule");
    loop {
        schedule
            .run_step(|now| {
                runtime.step(now);
                // A hardware cutoff is latched until reset. Withhold the
                // heartbeat, so the independent watchdog resets the board
                // into the initial disarmed state. Normal recoverable app
                // faults continue to be serviced for diagnostics.
                if !motor::tripped() {
                    runtime.watchdog.pulse();
                }
            })
            .expect("balance task context");
    }
}

pub fn run() -> ! {
    motor::early_stop();
    let dp = pac::Peripherals::take().expect("peripherals");
    let mut cp = cortex_m::Peripherals::take().expect("core peripherals");
    reserve_hardware().expect("board pin ownership");
    let reset = crate::boot::Reset(dp.RCC.csr().read().bits());
    dp.RCC.csr().modify(|_, w| w.rmvf().set_bit());
    let clock = Stm32Clock::from_8mhz_crystal(dp.RCC, dp.FLASH);
    let hz = clock.cpu_hz();
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();
    let before = DWT::cycle_count();
    cortex_m::asm::delay(64);
    let cycle_counter_ok = DWT::cycle_count() != before;
    let clock_ok = hz == 72_000_000 && cycle_counter_ok;
    // Independent cutoff has strictly higher IRQ urgency than Bluetooth.
    // SysTick and PendSV priorities are configured by the RTOS at startup.
    unsafe {
        cp.NVIC.set_priority(pac::Interrupt::TIM1_UP, 0x10);
        cp.NVIC.set_priority(pac::Interrupt::EXTI9_5, 0x60);
        cp.NVIC.set_priority(pac::Interrupt::USART3, 0x80);
    }
    let serial =
        singleton!(: Stm32Uart1 = Stm32Uart1::init(clock.pclk2_hz, 115_200)).expect("console");
    gienah_os::init("STM32F103C8 YB-BST01", "ARM Cortex-M3", hz, serial);
    kinfo!(
        "YB-BST01 start DISARMED | PLL/DWT={} | reset={}",
        clock_ok,
        reset.label()
    );
    kinfo!(
        "0327 CONT | RCC_CSR={:#010x} | power-on={}",
        reset.0,
        reset.cold()
    );
    kinfo!(
        "USART3 Bluetooth 9600 8N1 | USART1 diagnostics 115200 8N1 | 0327 direct | DMP 100Hz | PD 5ms PI 40ms | M1 R M2 L"
    );
    let (motor, deadline_ok) = MotorPair::init(dp.TIM2, dp.TIM1, clock.pclk2_hz);
    kinfo!("TIM1 12ms cutoff self-test={}", deadline_ok);
    let encoders = Encoders::init(dp.TIM3, dp.TIM4);
    let bluetooth = BufferedUart3::init(dp.USART3, clock.pclk1_hz, 9600).expect("Bluetooth UART");
    let bus = if clock_ok {
        let _ = dp.I2C1;
        SoftI2cPb8Pb9::init(clock).ok()
    } else {
        None
    };
    let adc = Stm32Adc1::new();
    let indicator = ActiveLowLed(Stm32GpioPin::into_push_pull_output(GpioPort::C, 13, true));
    let flight = singleton!(: Flight = Flight::default()).expect("flight buffer");
    let started = Sensor::start(bus, hz);
    let sensor = singleton!(: Sensor = started).expect("IMU");
    // Cold POR/NRST + battery present at tick zero. Use the anti-jitter
    // 200 Hz SmoothLoop controller on the physical YB-BST01 vehicle.
    let controller =
        Controller::smooth_boot(sensor.bias != dmp::BiasCalibration::None, reset.cold());
    // Subscribe before starting hardware watchdog/scheduler: even if
    // the control task never reaches its first instruction, idle cannot
    // keep feeding the IWDG beyond the missing heartbeat deadline.
    let watchdog = gienah_os::watchdog::subscribe_named("balance", WATCHDOG_BUDGET_MS)
        .expect("control heartbeat");
    #[cfg(feature = "watchdog")]
    let watchdog_ok = {
        let ok = gienah_stm32f1_hal::Stm32Iwdg::start_240ms(dp.IWDG).is_ok();
        // Even when verification fails, the IWDG might already be running.
        // Feed it under OS supervision for diagnostics, keeping motors locked.
        gienah_os::watchdog::enable(watchdog_feed);
        ok
    };
    #[cfg(not(feature = "watchdog"))]
    let watchdog_ok = false;
    let runtime = singleton!(: Runtime = Runtime {
        controller,
        flight,
        indicator,
        motor,
        encoders,
        bluetooth,
        adc,
        clock_ok: clock_ok && deadline_ok,
        watchdog_ok,
        watchdog,
        cycles_per_ms: hz / 1000,
        previous_overrun: false,
        previous_tick: None,
        observing: false,
        pending_phase: None,
    })
    .expect("runtime");
    let stack = singleton!(: [u8; CONTROL_STACK] = [0; CONTROL_STACK]).expect("control stack");
    gienah_kernel::set_stack_overflow_hook(Some(crate::stack_overflow));
    spawn_static(
        "balance",
        CONTROL_PRIORITY,
        stack,
        control_task,
        (runtime as *mut Runtime).cast::<()>(),
    )
    .expect("balance task");
    let imu_stack = singleton!(: [u8; IMU_STACK] = [0; IMU_STACK]).expect("IMU stack");
    spawn_static(
        "balance_imu",
        CONTROL_PRIORITY - 1,
        imu_stack,
        imu_task,
        (sensor as *mut Sensor).cast::<()>(),
    )
    .expect("IMU task");
    start_scheduler(hz)
}
