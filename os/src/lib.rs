//! # `gienah-os` — Chip-Agnostic OS System Services & Pluggable Device Layer
//!
//! Sits strictly above `gienah-kernel` (Microkernel) and `gienah-hal` (HAL Traits), providing:
//! - [`device`]: Runtime hot-pluggable peripheral manager (`GPIO`, `PWM`, `ADC`, `I2C`, `SPI`, `Display`, `Wi-Fi`, `BLE`)
//! - [`drivers`]: Portable drivers (`Ssd1306SharedI2c` 128x64 OLED, `AtWifiDriver`, `AtBleDriver`)
//! - [`console`]: Priority-inherited thread-safe serial console & leveled logging (`kprintln!`, `kinfo!`, `kwarn!`, `kerror!`)
//! - [`shell`]: Interactive UART diagnostic & IO control shell (`dev`, `gpio`, `pwm`, `adc`, `i2c`, `disp`, `wifi`, `ble`, `ps`, `free`)
//! - [`event_group`]: 32-bit `EventGroup` (`Any`/`All` multi-flag synchronization)
//! - [`timer`]: One-shot & periodic Software Timer service hooked into the microkernel tick

#![cfg_attr(not(test), no_std)]

#[cfg(feature = "alloc")]
extern crate alloc;

pub mod console;
pub mod demo;
pub mod device;
pub mod drivers;
pub mod event_group;
pub mod qemu_sim;
pub mod shell;
pub mod timer;

pub use event_group::{EventGroup, EventWaitMode};
pub use gienah_hal as hal;
pub use gienah_kernel as kernel;
pub use timer::{TimerId, TimerMode};

pub mod prelude {
    pub use crate::event_group::{EventGroup, EventWaitMode};
    pub use crate::timer::{TimerId, TimerMode};
    pub use crate::{kerror, kinfo, kprint, kprintln, kwarn};
    pub use gienah_hal::{
        ActiveHighLed, ActiveLowLed, AdcController, BleState, BluetoothModule, ClockInfo,
        DeviceClass, DisplayModule, GpioController, HalError, I2cBus, InputPin, Led, OpenDrainPin,
        OutputPin, PinMode, PlugState, PwmController, SerialPort, SerialRead, SerialWrite, SoftI2c,
        SoftSpi, SpiBus, StatefulOutputPin, Watchdog, WifiLinkState, WifiModule,
    };
    #[cfg(feature = "alloc")]
    pub use gienah_kernel::{spawn, spawn_closure};
    pub use gienah_kernel::{
        context_switch_count, current_task_id, delay_ms, delay_ticks, delay_until, list_tasks,
        spawn_static, start_scheduler, task_info, tick_count, yield_now, BinarySemaphore,
        CountingSemaphore, KernelError, Mutex, Priority, Queue, SystemHeapProxy, TaskId, TaskInfo,
        TaskState, Timeout, SYSTEM_HEAP,
    };
}

pub fn init(
    board_name: &'static str,
    arch_name: &'static str,
    cpu_hz: u32,
    console_port: &'static mut (dyn gienah_hal::SerialPort + Send),
) {
    gienah_kernel::SYSTEM_HEAP.init();
    timer::init_service();
    console::attach(console_port);

    kprintln!("\n============================================================");
    kprintln!("  GienahOS v0.3.0 — Pluggable IO & Microkernel Embedded OS");
    kprintln!(
        "  Board: {} | Arch: {} @ {} MHz",
        board_name,
        arch_name,
        cpu_hz / 1_000_000
    );
    kprintln!("  Type 'help' or 'dev' in UART (115200 8N1) for IO & Shell");
    kprintln!("============================================================");
}

#[cfg(test)]
mod tests {
    use super::drivers::{AtBleDriver, AtWifiDriver, Ssd1306SharedI2c};
    use super::prelude::*;
    use super::*;
    use core::ptr;
    use core::sync::atomic::{AtomicU32, Ordering};
    use std::string::String;
    use std::sync::Mutex as StdMutex;
    use std::vec::Vec;

    static OS_TEST_LOCK: StdMutex<()> = StdMutex::new(());

    struct MockSerial {
        tx: Vec<u8>,
        rx: Vec<u8>,
        auto_ok: bool,
    }

    impl MockSerial {
        fn new(auto_ok: bool) -> Self {
            Self {
                tx: Vec::new(),
                rx: Vec::new(),
                auto_ok,
            }
        }
    }

    impl SerialWrite for MockSerial {
        fn write_byte(&mut self, byte: u8) {
            self.tx.push(byte);
            if self.auto_ok && byte == b'\n' {
                self.rx.extend_from_slice(b"OK\r\n");
            }
        }
        fn flush(&mut self) {}
    }

    impl SerialRead for MockSerial {
        fn try_read_byte(&mut self) -> Option<u8> {
            if self.rx.is_empty() {
                None
            } else {
                Some(self.rx.remove(0))
            }
        }
    }

    struct MockI2c {
        oled_plugged_in: bool,
        tx_packets: usize,
    }

    impl I2cBus for MockI2c {
        fn write(&mut self, addr7: u8, _bytes: &[u8]) -> Result<(), HalError> {
            if addr7 == 0x3C && self.oled_plugged_in {
                self.tx_packets += 1;
                Ok(())
            } else {
                Err(HalError::BusNack)
            }
        }
        fn read(&mut self, _addr7: u8, _buf: &mut [u8]) -> Result<(), HalError> {
            Err(HalError::BusNack)
        }
        fn write_read(&mut self, _a: u8, _w: &[u8], _r: &mut [u8]) -> Result<(), HalError> {
            Err(HalError::BusNack)
        }
    }

    struct MockBoardIo {
        pins: [bool; 16],
        pwm: [Option<(u32, u16)>; 4],
    }

    impl GpioController for MockBoardIo {
        fn is_pin_valid(&self, pin: u8) -> bool {
            pin < 16 && pin != 6 // Simulate reserved pin 6
        }
        fn set_pin_mode(&mut self, pin: u8, _mode: PinMode) -> Result<(), HalError> {
            if !self.is_pin_valid(pin) {
                return Err(HalError::InvalidChannel);
            }
            Ok(())
        }
        fn write_pin(&mut self, pin: u8, high: bool) -> Result<(), HalError> {
            if !self.is_pin_valid(pin) {
                return Err(HalError::InvalidChannel);
            }
            self.pins[pin as usize] = high;
            Ok(())
        }
        fn read_pin(&self, pin: u8) -> Result<bool, HalError> {
            if !self.is_pin_valid(pin) {
                return Err(HalError::InvalidChannel);
            }
            Ok(self.pins[pin as usize])
        }
        fn toggle_pin(&mut self, pin: u8) -> Result<bool, HalError> {
            if !self.is_pin_valid(pin) {
                return Err(HalError::InvalidChannel);
            }
            self.pins[pin as usize] = !self.pins[pin as usize];
            Ok(self.pins[pin as usize])
        }
    }

    impl PwmController for MockBoardIo {
        fn max_channel(&self) -> u8 {
            3
        }
        fn set_pwm(&mut self, ch: u8, freq: u32, duty: u16) -> Result<(), HalError> {
            if ch > 3 {
                return Err(HalError::InvalidChannel);
            }
            self.pwm[ch as usize] = Some((freq, duty));
            Ok(())
        }
        fn disable_pwm(&mut self, ch: u8) -> Result<(), HalError> {
            if ch > 3 {
                return Err(HalError::InvalidChannel);
            }
            self.pwm[ch as usize] = None;
            Ok(())
        }
        fn get_pwm(&self, ch: u8) -> Result<Option<(u32, u16)>, HalError> {
            if ch > 3 {
                return Err(HalError::InvalidChannel);
            }
            Ok(self.pwm[ch as usize])
        }
    }

    impl AdcController for MockBoardIo {
        fn resolution_bits(&self) -> u8 {
            10
        }
        fn read_raw(&mut self, ch: u8) -> Result<u16, HalError> {
            if ch > 1 {
                return Err(HalError::InvalidChannel);
            }
            Ok(512)
        }
        fn read_millivolts(&mut self, ch: u8) -> Result<u16, HalError> {
            if ch > 1 {
                return Err(HalError::InvalidChannel);
            }
            Ok(1600)
        }
    }

    fn dummy_task(_: *mut ()) {}

    #[test]
    fn os_software_timers_via_microkernel_tick_hook() {
        let _g = OS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        gienah_kernel::scheduler::test_reset_kernel();
        timer::reset_for_test();

        let _t = spawn("worker", 3, 512, dummy_task, ptr::null_mut()).unwrap();
        gienah_kernel::scheduler::test_start_simulated();

        static ONCE: AtomicU32 = AtomicU32::new(0);
        static PERIODIC: AtomicU32 = AtomicU32::new(0);
        ONCE.store(0, Ordering::SeqCst);
        PERIODIC.store(0, Ordering::SeqCst);

        fn cb_once(_: *mut ()) {
            ONCE.fetch_add(1, Ordering::SeqCst);
        }
        fn cb_per(_: *mut ()) {
            PERIODIC.fetch_add(1, Ordering::SeqCst);
        }

        let t1 = timer::create("once", 3, TimerMode::OneShot, cb_once, ptr::null_mut()).unwrap();
        let t2 = timer::create("per", 2, TimerMode::Periodic, cb_per, ptr::null_mut()).unwrap();
        timer::start(t1).unwrap();
        timer::start(t2).unwrap();

        for _ in 0..7 {
            gienah_kernel::scheduler::on_tick_isr();
        }

        assert_eq!(ONCE.load(Ordering::SeqCst), 1);
        assert!(!timer::is_active(t1).unwrap());
        assert_eq!(PERIODIC.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn os_event_group_wait_any_and_wait_all() {
        let _g = OS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        gienah_kernel::scheduler::test_reset_kernel();

        static EVENTS: EventGroup = EventGroup::new(0);
        EVENTS.clear_bits(0xFFFF_FFFF);

        let t_waiter = spawn("waiter", 6, 512, dummy_task, ptr::null_mut()).unwrap();
        assert_eq!(gienah_kernel::scheduler::test_start_simulated(), t_waiter);

        gienah_kernel::port::host_mock::set_yield_hook(Some(alloc::boxed::Box::new(|| {
            gienah_kernel::scheduler::test_step_switch();
            gienah_kernel::scheduler::on_tick_isr();
            let _ = EVENTS.set_bits_from_isr(0b01);
            gienah_kernel::port::host_mock::set_yield_hook(Some(alloc::boxed::Box::new(|| {
                gienah_kernel::scheduler::test_step_switch();
                gienah_kernel::scheduler::on_tick_isr();
                let _ = EVENTS.set_bits_from_isr(0b10);
            })));
        })));

        let matched = EVENTS
            .wait_bits(0b11, EventWaitMode::All, true, Timeout::Ticks(10))
            .unwrap();
        assert_eq!(matched, 0b11);
        assert_eq!(EVENTS.get_bits(), 0);
    }

    #[test]
    fn pluggable_devices_hotplug_lifecycle_and_shell_io_commands() {
        let _g = OS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        gienah_kernel::scheduler::test_reset_kernel();
        device::reset_for_test();
        shell::reset_for_test();

        let _t = spawn("app_task", 5, 1024, dummy_task, ptr::null_mut()).unwrap();
        gienah_kernel::scheduler::test_start_simulated();

        let console_mock = alloc::boxed::Box::leak(alloc::boxed::Box::new(MockSerial::new(false)));
        init("HotPlugBoard", "HostMock", 80_000_000, console_mock);

        // 1. Bare board first: register ONLY onboard GPIO + PWM + ADC + I2C (no screen plugged in, no Wi-Fi, no BLE!)
        let io_gpio = alloc::boxed::Box::leak(alloc::boxed::Box::new(MockBoardIo {
            pins: [false; 16],
            pwm: [None; 4],
        }));
        let io_pwm = alloc::boxed::Box::leak(alloc::boxed::Box::new(MockBoardIo {
            pins: [false; 16],
            pwm: [None; 4],
        }));
        let io_adc = alloc::boxed::Box::leak(alloc::boxed::Box::new(MockBoardIo {
            pins: [false; 16],
            pwm: [None; 4],
        }));
        let i2c_bus = alloc::boxed::Box::leak(alloc::boxed::Box::new(MockI2c {
            oled_plugged_in: false,
            tx_packets: 0,
        }));
        let i2c_raw: *mut MockI2c = i2c_bus;
        let ssd = alloc::boxed::Box::leak(alloc::boxed::Box::new(Ssd1306SharedI2c::new()));

        device::register_gpio("mock-gpio", io_gpio);
        device::register_pwm("mock-pwm", io_pwm);
        device::register_adc("mock-adc", io_adc);
        device::register_i2c("mock-i2c", i2c_bus);
        device::register_display(ssd);

        // Probe when OLED is NOT plugged in -> disp0=Offline, wifi0=Unmounted, ble0=Unmounted!
        let (d0, w0, b0) = device::probe_all();
        assert_eq!(d0, PlugState::Offline);
        assert_eq!(w0, PlugState::Unmounted);
        assert_eq!(b0, PlugState::Unmounted);

        // Calling display / wifi / ble while absent degrades gracefully with `NotAttached`!
        assert_eq!(
            device::with_display(|d| d.write_text(0, 0, "hi")),
            Err(HalError::NotAttached)
        );
        assert_eq!(
            device::with_wifi(|w| Ok(w.link_state())),
            Err(HalError::NotAttached)
        );

        // Test onboard GPIO, PWM, ADC via Shell commands
        let mut out = String::new();
        shell::execute_line_to("gpio mode 4 out", &mut out);
        shell::execute_line_to("gpio set 4 1", &mut out);
        shell::execute_line_to("gpio get 4", &mut out);
        assert!(out.contains("GPIO 4 == 1"));

        out.clear();
        shell::execute_line_to("gpio set 6 1", &mut out); // Reserved pin 6 must be rejected safely!
        assert!(out.contains("invalid or reserved"));

        out.clear();
        shell::execute_line_to("pwm set 2 1000 750", &mut out);
        shell::execute_line_to("pwm get 2", &mut out);
        assert!(out.contains("75.0% (750/1000)"));

        out.clear();
        shell::execute_line_to("adc 1", &mut out);
        assert!(out.contains("1600 mV"));

        // 2. Now simulate HOT-PLUGGING the SSD1306 OLED onto I2C + attaching BLE & Wi-Fi AT modules!
        unsafe {
            (*i2c_raw).oled_plugged_in = true;
        }
        let wifi_drv = alloc::boxed::Box::leak(alloc::boxed::Box::new(AtWifiDriver::new(
            MockSerial::new(true), // responds "OK\r\n"
            32,
        )));
        let ble_drv = alloc::boxed::Box::leak(alloc::boxed::Box::new(AtBleDriver::new(
            MockSerial::new(false), // unplugged UART -> no "OK", must stay Offline!
            32,
        )));
        device::register_wifi(wifi_drv);
        device::register_bluetooth(ble_drv);

        out.clear();
        shell::execute_line_to("dev scan", &mut out);
        assert!(out.contains("disp0=ONLINE"));
        assert!(out.contains("wifi0=ONLINE"));
        assert!(out.contains("ble0=OFFLINE")); // BLE module didn't answer AT -> safely OFFLINE!

        out.clear();
        shell::execute_line_to("i2c scan", &mut out);
        assert!(out.contains("0x3C"));

        out.clear();
        shell::execute_line_to("disp text 1 HelloOLED", &mut out);
        assert!(out.contains("Display row 1 <= \"HelloOLED\""));

        out.clear();
        shell::execute_line_to("wifi connect MyAP secret123", &mut out);
        assert!(out.contains("192.168.4.2"));

        // 3. Now simulate HOT-UNPLUGGING the OLED mid-run: next write gets BusNack and auto-marks disp0 OFFLINE!
        unsafe {
            (*i2c_raw).oled_plugged_in = false;
        }
        assert_eq!(
            device::with_display(|d| d.write_text(0, 1, "gone")),
            Err(HalError::BusNack)
        );
        out.clear();
        shell::execute_line_to("dev list", &mut out);
        assert!(out.contains("disp0   Display   OFFLINE"));
    }
}
