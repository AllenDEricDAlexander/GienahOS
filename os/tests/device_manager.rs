use std::cell::Cell;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use gienah_os::{
    console, device,
    drivers::Ssd1306SharedI2c,
    hal::{
        AdcController, GpioController, HalError, I2cBus, NetStack, OpenDrainPin, PinMode,
        PlugState, PwmController, SerialRead, SerialWrite, SocketId, SoftI2c, WifiApInfo,
        WifiLinkState, WifiStationStatus,
    },
    io::{CancellationToken, IoOptions},
    kernel::Timeout,
    resource::{self, Access, Owner, Resource},
};
use gienah_service::shell;

const POLL: Timeout = Timeout::Immediate;

struct TestBus {
    value: u8,
    writes: Arc<AtomicUsize>,
}

impl I2cBus for TestBus {
    fn write(&mut self, addr: u8, _: &[u8]) -> Result<(), HalError> {
        if !matches!(addr, 0x3c | 0x3d) {
            return Err(HalError::BusNack);
        }
        self.writes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn read(&mut self, _: u8, data: &mut [u8]) -> Result<(), HalError> {
        data.fill(self.value);
        Ok(())
    }

    fn write_read(&mut self, addr: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError> {
        self.write(addr, wr)?;
        self.read(addr, rd)
    }
}

fn bus(name: &'static str, value: u8, writes: &Arc<AtomicUsize>) -> device::DeviceHandle {
    device::register_i2c_named(
        name,
        "test-bus",
        Box::leak(Box::new(TestBus {
            value,
            writes: writes.clone(),
        })),
    )
    .unwrap()
}

fn sample(handle: device::DeviceHandle) -> Result<u8, HalError> {
    device::with_i2c_handle(handle, POLL, |bus| {
        let mut value = [0];
        bus.write_read(0x3c, &[0], &mut value)?;
        Ok(value[0])
    })
}

struct Gpio([bool; 16]);
impl GpioController for Gpio {
    fn is_pin_valid(&self, pin: u8) -> bool {
        pin < 16
    }
    fn set_pin_mode(&mut self, _: u8, _: PinMode) -> Result<(), HalError> {
        Ok(())
    }
    fn write_pin(&mut self, pin: u8, high: bool) -> Result<(), HalError> {
        self.0[pin as usize] = high;
        Ok(())
    }
    fn read_pin(&self, pin: u8) -> Result<bool, HalError> {
        Ok(self.0[pin as usize])
    }
    fn toggle_pin(&mut self, pin: u8) -> Result<bool, HalError> {
        self.0[pin as usize] = !self.0[pin as usize];
        Ok(self.0[pin as usize])
    }
}

struct Pwm([Option<(u32, u16)>; 16]);
impl PwmController for Pwm {
    fn max_channel(&self) -> u8 {
        15
    }
    fn set_pwm(&mut self, ch: u8, freq: u32, duty: u16) -> Result<(), HalError> {
        if freq == 777 {
            return Err(HalError::Unsupported);
        }
        self.0[ch as usize] = Some((freq, duty));
        Ok(())
    }
    fn disable_pwm(&mut self, ch: u8) -> Result<(), HalError> {
        self.0[ch as usize] = None;
        Ok(())
    }
    fn get_pwm(&self, ch: u8) -> Result<Option<(u32, u16)>, HalError> {
        Ok(self.0[ch as usize])
    }
}

struct Adc(Arc<AtomicUsize>);
impl AdcController for Adc {
    fn resolution_bits(&self) -> u8 {
        12
    }
    fn gpio_pin(&self, ch: u8) -> Option<u8> {
        Some(ch)
    }
    fn read_raw(&mut self, _: u8) -> Result<u16, HalError> {
        let n = self.0.fetch_add(1, Ordering::Relaxed);
        Ok([123, 2048][n % 2])
    }
    fn read_millivolts(&mut self, channel: u8) -> Result<u16, HalError> {
        self.read_sample(channel).map(|(_, millivolts)| millivolts)
    }
    fn read_sample(&mut self, channel: u8) -> Result<(u16, u16), HalError> {
        let raw = self.read_raw(channel)?;
        Ok((raw, ((u32::from(raw) * 3300) / 4095) as u16))
    }
}

struct Serial(Arc<Mutex<Vec<u8>>>);
impl SerialWrite for Serial {
    fn write_byte(&mut self, byte: u8) {
        self.0.lock().unwrap().push(byte);
    }
    fn flush(&mut self) {}
}
impl SerialRead for Serial {
    fn try_read_byte(&mut self) -> Option<u8> {
        None
    }
}

struct Radio(bool);
impl NetStack for Radio {
    fn driver_name(&self) -> &'static str {
        "test-radio"
    }
    fn probe(&mut self) -> bool {
        true
    }
    fn poll(&mut self) -> Result<(), HalError> {
        Ok(())
    }
    fn station_status(&self) -> WifiStationStatus {
        let mut state = WifiStationStatus::disconnected();
        if self.0 {
            state.connected = true;
            state.ip = [192, 168, 1, 99];
        }
        state
    }
    fn connect_ap(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
        self.0 = true;
        Ok(self.station_status().ip)
    }
    fn disconnect_ap(&mut self) -> Result<(), HalError> {
        self.0 = false;
        Ok(())
    }
    fn start_config_portal(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
        Err(HalError::Unsupported)
    }
    fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
        panic!("disconnect should preserve credentials")
    }
    fn scan_networks(&mut self, _: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
        Ok((0, 0))
    }
    fn tcp_listen(&mut self, _: u16) -> Result<(), HalError> {
        Ok(())
    }
    fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
        Ok(None)
    }
    fn tcp_connect(&mut self, _: &str, _: u16) -> Result<SocketId, HalError> {
        Err(HalError::Unsupported)
    }
    fn tcp_is_connected(&mut self, _: SocketId) -> bool {
        false
    }
    fn tcp_send(&mut self, _: SocketId, _: &[u8]) -> Result<usize, HalError> {
        Err(HalError::NotAttached)
    }
    fn tcp_recv(&mut self, _: SocketId, _: &mut [u8]) -> Result<usize, HalError> {
        Err(HalError::NotAttached)
    }
    fn tcp_close(&mut self, _: SocketId) -> Result<(), HalError> {
        Ok(())
    }
}

#[test]
fn registry_ownership_io_and_lifecycle() {
    // Each integration test executable gets a fresh registry. No scheduler
    // is running here, exercising the boot/hosted callback access path.
    let writes0 = Arc::new(AtomicUsize::new(0));
    let writes1 = Arc::new(AtomicUsize::new(0));
    let a = bus("i2c0", 0x10, &writes0);
    let b = bus("i2c1", 0x20, &writes1);
    assert_eq!(sample(a).unwrap(), 0x10);
    assert_eq!(sample(b).unwrap(), 0x20);
    assert_eq!(device::snapshot_devices().iter().flatten().count(), 2);
    assert!(device::describe(b)
        .unwrap()
        .supports(device::Capability::I2c));

    // Same bus cannot be mutably re-entered, while a distinct instance
    // may be used in the callback. Metadata stays visible and consistent.
    device::with_i2c_handle(a, POLL, |_| {
        assert!(device::describe(a)?.busy);
        assert_eq!(sample(a), Err(HalError::Busy));
        assert_eq!(sample(b)?, 0x20);
        assert_eq!(device::detach(a, POLL), Err(HalError::Busy));
        Ok(())
    })
    .unwrap();
    assert!(!device::describe(a).unwrap().busy);

    // Exercise true concurrent host callbacks. The registry's short
    // critical sections transfer ownership, while the operation itself
    // can proceed without holding the registry lock.
    let (started, operating) = std::sync::mpsc::channel();
    let (finish, resume) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            device::with_i2c_handle(a, POLL, |_| {
                started.send(()).unwrap();
                resume.recv().unwrap();
                Ok(())
            })
            .unwrap();
        });
        operating.recv().unwrap();
        assert_eq!(sample(a), Err(HalError::Busy));
        assert_eq!(sample(b), Ok(0x20));
        finish.send(()).unwrap();
    });
    assert_eq!(sample(a), Ok(0x10));

    let first = Owner::new(301).unwrap();
    let second = Owner::new(302).unwrap();
    let shared = device::lease(a, first, Access::Shared).unwrap();
    let other = device::lease(a, second, Access::Shared).unwrap();
    assert!(matches!(
        device::lease(a, first, Access::Exclusive),
        Err(HalError::Busy)
    ));
    assert_eq!(device::detach(a, POLL), Err(HalError::Busy));
    drop(other);
    let exclusive = device::lease(a, first, Access::Exclusive).unwrap();
    assert_eq!(sample(a), Err(HalError::Busy));
    device::with_i2c_request(a, exclusive.options(POLL), |bus| bus.write(0x3c, &[1])).unwrap();
    drop(exclusive);
    let other = device::lease(a, second, Access::Shared).unwrap();
    drop(other);
    drop(shared);

    // Explicit reservations survive transient leases, and a shared lease
    // can coexist with another owner after any exclusive claim is released.
    let timer = Resource::Timer(3);
    resource::reserve(timer, first).unwrap();
    let nested = resource::claim(timer, first, Access::Shared).unwrap();
    assert!(matches!(
        resource::claim(timer, second, Access::Shared),
        Err(HalError::Busy)
    ));
    drop(nested);
    assert!(matches!(
        resource::claim(timer, second, Access::Shared),
        Err(HalError::Busy)
    ));
    resource::release_reservation(timer, first).unwrap();
    let view = resource::claim(timer, first, Access::Shared).unwrap();
    let upgrade = resource::claim(timer, first, Access::Exclusive).unwrap();
    assert!(matches!(
        resource::claim(timer, second, Access::Shared),
        Err(HalError::Busy)
    ));
    drop(upgrade);
    let parallel = resource::claim(timer, second, Access::Shared).unwrap();
    drop(parallel);
    drop(view);

    // Owner cleanup refuses to clear any reservation while a live lease
    // remains. It releases only that owner's reservations after quiescence.
    resource::reserve_pin(90, first).unwrap();
    resource::reserve_pin(91, first).unwrap();
    resource::reserve_pin(92, second).unwrap();
    let active = resource::claim(Resource::Pin(90), first, Access::Exclusive).unwrap();
    assert_eq!(
        resource::release_owner_reservations(first),
        Err(HalError::Busy)
    );
    let status = (0..resource::RESOURCE_CLAIM_CAPACITY)
        .filter_map(resource::claim_by_index)
        .find(|d| d.resource == Resource::Pin(90) && d.owner == first)
        .unwrap();
    assert!(status.reserved && status.exclusive_leases == 1);
    drop(active);
    assert_eq!(resource::release_owner_reservations(first), Ok(2));
    assert!(matches!(
        resource::claim(Resource::Pin(92), first, Access::Exclusive),
        Err(HalError::Busy)
    ));
    assert_eq!(resource::release_owner_reservations(second), Ok(1));

    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let options = IoOptions::new(Owner::GENERAL, POLL).cancellable(&cancellation);
    assert_eq!(
        device::with_i2c_request(a, options, |_| -> Result<(), HalError> {
            panic!("cancelled dispatch")
        }),
        Err(HalError::Cancelled)
    );

    // An SSD1306 bound to bus 1 retains that particular address. Identical
    // 7-bit addresses on another physical bus are independent resources.
    let writes0_before = writes0.load(Ordering::Relaxed);
    let writes1_before = writes1.load(Ordering::Relaxed);
    let display = device::register_display_named(
        "disp0",
        Box::leak(Box::new(Ssd1306SharedI2c::new_on(b, 0x3c))),
    )
    .unwrap();
    assert_eq!(device::probe(display, POLL), Ok(PlugState::Online));
    assert_eq!(writes0.load(Ordering::Relaxed), writes0_before);
    assert!(writes1.load(Ordering::Relaxed) > writes1_before);
    assert_eq!(
        device::with_i2c_handle(b, POLL, |bus| bus.write(0x3c, &[1])),
        Err(HalError::Busy)
    );
    assert_eq!(sample(a), Ok(0x10));
    let other_address = device::register_display_named(
        "disp1",
        Box::leak(Box::new(Ssd1306SharedI2c::new_on(b, 0x3d))),
    )
    .unwrap();
    assert_eq!(device::probe(other_address, POLL), Ok(PlugState::Online));
    let duplicate = device::register_display_named(
        "disp2",
        Box::leak(Box::new(Ssd1306SharedI2c::new_on(b, 0x3c))),
    )
    .unwrap();
    assert_eq!(device::probe(duplicate, POLL), Ok(PlugState::Offline));
    assert_eq!(device::detach(b, POLL), Err(HalError::Busy));
    device::detach(display, POLL).unwrap();
    assert_eq!(device::probe(duplicate, POLL), Ok(PlugState::Online));
    device::detach(other_address, POLL).unwrap();
    device::detach(duplicate, POLL).unwrap();

    // Remounting a released static driver needs no new mutable borrow.
    // A failed mount due to a name conflict preserves the detached driver.
    let mut removed = device::unregister(b, POLL).unwrap();
    assert_eq!(sample(b), Err(HalError::StaleHandle));
    assert_eq!(removed.remount("i2c0"), Err(HalError::Busy));
    let mounted = removed.remount("i2c1").unwrap();
    assert_eq!(mounted.slot_index(), b.slot_index());
    assert_ne!(mounted.generation(), b.generation());
    assert_eq!(removed.remount("another"), Err(HalError::NotAttached));
    assert_eq!(sample(mounted), Ok(0x20));

    // Board reservations constrain both old typed accessors and new handles.
    device::register_gpio("test-gpio", Box::leak(Box::new(Gpio([false; 16]))));
    device::register_pwm("test-pwm", Box::leak(Box::new(Pwm([None; 16]))));
    let adc_reads = Arc::new(AtomicUsize::new(0));
    device::register_adc("test-adc", Box::leak(Box::new(Adc(adc_reads.clone()))));
    resource::reserve_pin(4, Owner::I2C).unwrap();
    assert_eq!(
        device::with_gpio(|g| g.write_pin(4, true)),
        Err(HalError::Busy)
    );
    assert_eq!(
        device::with_pwm(|p| p.set_pwm(4, 1_000, 500)),
        Err(HalError::Busy)
    );
    device::with_gpio_owned(Owner::I2C, |g| g.write_pin(4, true)).unwrap();

    device::with_pwm(|p| p.set_pwm(6, 1_000, 450)).unwrap();
    assert_eq!(
        device::with_gpio(|g| g.write_pin(6, true)),
        Err(HalError::Busy)
    );
    assert_eq!(device::with_adc(|a| a.read_raw(6)), Err(HalError::Busy));
    assert_eq!(device::with_adc(|a| a.read_sample(6)), Err(HalError::Busy));
    assert_eq!(adc_reads.load(Ordering::Relaxed), 0);
    assert_eq!(device::detach_named("pwm0", POLL), Err(HalError::Busy));
    device::with_pwm(|p| p.disable_pwm(6)).unwrap();
    device::with_gpio(|g| g.write_pin(6, true)).unwrap();
    // A varying analog signal exposes separate conversions for raw and mV.
    // Verify one conversion and a coherent pair per Shell request.
    let mut reading = String::new();
    shell::execute_line_to("adc 6", &mut reading);
    assert!(reading.contains("raw=123 | 99 mV"), "{}", reading);
    assert_eq!(adc_reads.load(Ordering::Relaxed), 1);
    reading.clear();
    shell::execute_line_to("adc 6", &mut reading);
    assert!(reading.contains("raw=2048 | 1650 mV"), "{}", reading);
    assert_eq!(adc_reads.load(Ordering::Relaxed), 2);
    assert_eq!(device::with_adc(|a| a.read_raw(6)), Ok(123));
    assert_eq!(device::with_adc(|a| a.read_millivolts(6)), Ok(1650));
    assert_eq!(adc_reads.load(Ordering::Relaxed), 4);
    assert_eq!(
        device::with_pwm(|p| p.set_pwm(7, 777, 500)),
        Err(HalError::Unsupported)
    );
    device::with_gpio(|g| g.write_pin(7, true)).unwrap();

    // Only net0 exists, and it provides the actual Wi-Fi link capability.
    let radio = device::register_net_named("net0", Box::leak(Box::new(Radio(false)))).unwrap();
    assert!(device::find("wifi0").is_none());
    assert_eq!(device::probe(radio, POLL), Ok(PlugState::Online));
    assert_eq!(device::find_online(device::Capability::Wifi), Some(radio));
    let mut line = String::new();
    shell::execute_line_to("wifi connect Lab pass", &mut line);
    assert!(line.contains("192.168.1.99"));
    assert_eq!(
        device::wifi_status().unwrap(),
        (
            "test-radio",
            WifiLinkState::Connected {
                ip: [192, 168, 1, 99]
            }
        )
    );
    device::wifi_disconnect().unwrap();
    assert_eq!(
        device::wifi_status().unwrap().1,
        WifiLinkState::Disconnected
    );
    line.clear();
    shell::execute_line_to("dev list", &mut line);
    assert!(line.contains("i2c1") && line.contains("net0"));
    assert!(!line.contains("wifi0") && !line.contains("UNMOUNTED"));

    // The actual console UART is also registered and protected from detach.
    let output = Arc::new(Mutex::new(Vec::new()));
    console::attach(Box::leak(Box::new(Serial(output.clone()))));
    let uart = device::find("uart0").unwrap();
    assert!(device::describe(uart)
        .unwrap()
        .supports(device::Capability::Serial));
    console::write_fmt(format_args!("hello"));
    let uart_io = IoOptions::new(Owner::CONSOLE, POLL);
    device::with_serial_request(uart, uart_io, |_| {
        console::write_emergency_fmt(format_args!("nested"));
        Ok(())
    })
    .unwrap();
    console::write_emergency_fmt(format_args!("!"));
    assert_eq!(*output.lock().unwrap(), b"hello!");
    assert_eq!(device::detach(uart, POLL), Err(HalError::Busy));

    // Force a second console access precisely between two formatted fields.
    // An emergency writer skips a busy UART, so its marker must not appear.
    struct Reading;
    impl std::fmt::Display for Reading {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            console::write_emergency_fmt(format_args!("interleaved"));
            f.write_str("4095")
        }
    }
    shell::register_command("test-reading", "", |_, out| {
        let _ = writeln!(out, "raw={} | 3300 mV", Reading);
    })
    .unwrap();
    shell::execute_line("test-reading");
    assert_eq!(*output.lock().unwrap(), b"hello!raw=4095 | 3300 mV\r\n");

    let mut extra = Vec::new();
    let names = [
        "extra0", "extra1", "extra2", "extra3", "extra4", "extra5", "extra6", "extra7", "extra8",
        "extra9", "extra10", "extra11", "extra12", "extra13", "extra14", "extra15",
    ];
    for &name in &names {
        let result = device::register_i2c_named(
            name,
            "extra-bus",
            Box::leak(Box::new(TestBus {
                value: 0,
                writes: writes0.clone(),
            })),
        );
        match result {
            Ok(handle) => extra.push(handle),
            Err(HalError::NoCapacity) => break,
            Err(error) => panic!("unexpected registration error {error:?}"),
        }
    }
    assert_eq!(
        device::snapshot_devices().iter().flatten().count(),
        device::DEVICE_SLOT_COUNT
    );
    assert_eq!(
        device::register_i2c_named(
            "over-capacity",
            "test-bus",
            Box::leak(Box::new(TestBus {
                value: 0,
                writes: writes0.clone(),
            }))
        ),
        Err(HalError::NoCapacity)
    );
    for handle in extra {
        device::detach(handle, POLL).unwrap();
    }

    #[cfg(not(feature = "sdk-hosted"))]
    exercise_rtos_waits(a);
}

#[cfg(not(feature = "sdk-hosted"))]
fn exercise_rtos_waits(handle: device::DeviceHandle) {
    use gienah_os::kernel::{self, port::host_mock, scheduler};
    fn dummy(_: *mut ()) {}

    scheduler::test_reset_kernel();
    let low = kernel::spawn("io-low", 2, 768, dummy, core::ptr::null_mut()).unwrap();
    let high = kernel::spawn("io-high", 9, 768, dummy, core::ptr::null_mut()).unwrap();
    kernel::suspend(high).unwrap();
    assert_eq!(scheduler::test_start_simulated(), low);

    device::with_i2c_handle(handle, POLL, |_| {
        kernel::resume(high).unwrap();
        scheduler::test_step_switch();
        assert_eq!(kernel::current_task_id(), Some(high));
        host_mock::set_yield_hook(Some(Box::new(move || {
            scheduler::test_step_switch();
            assert_eq!(kernel::current_task_id(), Some(low));
            assert_eq!(kernel::task_info(low).unwrap().effective_priority, 9);
            for _ in 0..4 {
                scheduler::on_tick_isr();
            }
        })));
        let timed: Result<(), HalError> =
            device::with_i2c_handle(handle, Timeout::Ticks(4), |_| {
                panic!("timed request dispatched")
            });
        host_mock::set_yield_hook(None);
        assert_eq!(timed, Err(HalError::Timeout));
        assert_eq!(kernel::current_task_id(), Some(high));
        assert_eq!(kernel::task_info(low).unwrap().effective_priority, 2);

        let token = Arc::new(CancellationToken::new());
        let waiter_token = token.clone();
        host_mock::set_yield_hook(Some(Box::new(move || {
            scheduler::test_step_switch();
            assert_eq!(kernel::current_task_id(), Some(low));
            waiter_token.cancel();
            for _ in 0..10 {
                scheduler::on_tick_isr();
            }
        })));
        let options = IoOptions::new(Owner::GENERAL, Timeout::Never).cancellable(&token);
        let cancelled: Result<(), HalError> =
            device::with_i2c_request(handle, options, |_| panic!("cancelled request dispatched"));
        host_mock::set_yield_hook(None);
        assert_eq!(cancelled, Err(HalError::Cancelled));
        assert_eq!(kernel::current_task_id(), Some(high));
        kernel::suspend(high).unwrap();
        assert_eq!(kernel::current_task_id(), Some(low));
        Ok(())
    })
    .unwrap();
    assert_eq!(sample(handle), Ok(0x10));
    assert_eq!(
        host_mock::with_interrupt(|| sample(handle)),
        Err(HalError::Unsupported)
    );
    scheduler::test_reset_kernel();
}

struct Wire {
    released: Rc<Cell<bool>>,
    held_low: bool,
}
impl OpenDrainPin for Wire {
    fn drive_low(&mut self) {
        self.released.set(false);
    }
    fn release_high(&mut self) {
        self.released.set(true);
    }
    fn is_line_high(&self) -> bool {
        self.released.get() && !self.held_low
    }
}

#[test]
fn i2c_clock_stretch_timeout_releases_both_lines() {
    let sda = Rc::new(Cell::new(true));
    let scl = Rc::new(Cell::new(true));
    let mut bus = SoftI2c::new(
        Wire {
            released: sda.clone(),
            held_low: false,
        },
        Wire {
            released: scl.clone(),
            held_low: true,
        },
        4,
    );
    assert_eq!(bus.write(0x3c, &[1]), Err(HalError::Timeout));
    assert_eq!(bus.probe_address_result(0x3c), Err(HalError::Timeout));
    assert!(scl.get() && sda.get());
    assert_eq!(bus.write(0x80, &[]), Err(HalError::InvalidChannel));
}
