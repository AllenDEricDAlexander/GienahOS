use super::drivers::{AtBleDriver, AtWifiDriver, Ssd1306SharedI2c};
use super::prelude::*;
use super::*;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(feature = "alloc"))]
use gienah_kernel::spawn;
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
        self.read_sample(ch).map(|(_, millivolts)| millivolts)
    }
    fn read_sample(&mut self, ch: u8) -> Result<(u16, u16), HalError> {
        Ok((self.read_raw(ch)?, 1600))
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
fn sdk_timers_coalesce_missed_periods_and_honor_callback_cancellation() {
    let _g = OS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    kernel::scheduler::test_reset_kernel();
    timer::reset_for_test();
    static CALLS: AtomicU32 = AtomicU32::new(0);
    CALLS.store(0, Ordering::Relaxed);
    fn add(_: *mut ()) {
        CALLS.fetch_add(1, Ordering::Relaxed);
    }
    fn cancel(arg: *mut ()) {
        // The argument remains on this test stack for the whole dispatch.
        let id = unsafe { *arg.cast::<timer::TimerId>() };
        timer::delete(id).unwrap();
    }
    let periodic = timer::create("periodic", 7, TimerMode::Periodic, add, ptr::null_mut()).unwrap();
    timer::start(periodic).unwrap();
    kernel::scheduler::advance_external_ticks(40).unwrap();
    kernel::scheduler::advance_external_ticks(1).unwrap();
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    kernel::scheduler::advance_external_ticks(1).unwrap();
    assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    timer::stop(periodic).unwrap();
    let mut victim = periodic;
    let first = timer::create(
        "cancel",
        2,
        TimerMode::OneShot,
        cancel,
        core::ptr::addr_of_mut!(victim).cast(),
    )
    .unwrap();
    victim = timer::create("victim", 2, TimerMode::OneShot, add, ptr::null_mut()).unwrap();
    timer::start(first).unwrap();
    timer::start(victim).unwrap();
    kernel::scheduler::advance_external_ticks(2).unwrap();
    assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    assert_eq!(timer::is_active(victim), Err(KernelError::InvalidHandle));
    assert_eq!(timer::active_count(), 0);
    timer::reset_for_test();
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
        let (_, should_switch) = EVENTS.set_bits_from_isr(0b01);
        assert!(!should_switch, "wait-all must remain blocked");
        gienah_kernel::scheduler::on_tick_isr();
        let (_, should_switch) = EVENTS.set_bits_from_isr(0b10);
        assert!(should_switch);
        assert_eq!(EVENTS.get_bits(), 0);
        // An interrupt occurring before the original waiter returns
        // must not change its result or clear the subsequent event.
        EVENTS.set_bits_from_isr(0b01);
    })));

    let matched = EVENTS
        .wait_bits(0b11, EventWaitMode::All, true, Timeout::Ticks(10))
        .unwrap();
    gienah_kernel::port::host_mock::set_yield_hook(None);
    assert_eq!(matched, 0b11);
    assert_eq!(
        EVENTS.wait_bits(0b01, EventWaitMode::Any, true, Timeout::Immediate),
        Ok(1)
    );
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

#[cfg(feature = "iot-base")]
#[test]
fn iot_crypto_sha256_kdf_and_md5_rfc_vectors() {
    // The cooperative password derivation can yield to a simulated task.
    // Share the fixture lock so it cannot consume another test's ISR hook.
    let _guard = OS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    gienah_kernel::scheduler::test_reset_kernel();
    use crate::iot::crypto::{constant_time_eq_32, derive_password, hex_encode_lower, Md5, Sha256};

    // FIPS 180-4 SHA-256("abc")
    let mut sha = Sha256::new();
    sha.update(b"abc");
    let digest = sha.finalize();
    let mut hex = [0u8; 64];
    hex_encode_lower(&digest, &mut hex);
    assert_eq!(
        core::str::from_utf8(&hex).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    // RFC 1321 MD5("The quick brown fox jumps over the lazy dog")
    let mut md5 = Md5::new();
    md5.update(b"The quick brown fox jumps over the lazy dog");
    let md5_hex = md5.finalize_hex();
    assert_eq!(
        core::str::from_utf8(&md5_hex).unwrap(),
        "9e107d9d372bb6826bd81d3542a419d6"
    );

    // 4096-round salted SHA-256 password derivation & constant-time comparison
    let salt = *b"0123456789abcdef";
    let d1 = derive_password(b"123456", &salt);
    let d2 = derive_password(b"123456", &salt);
    let d_wrong = derive_password(b"123457", &salt);
    assert!(constant_time_eq_32(&d1, &d2));
    assert!(!constant_time_eq_32(&d1, &d_wrong));
}

#[cfg(feature = "iot")]
#[test]
fn iot_ab_flash_config_web_auth_mqtt_commands_and_ota() {
    use crate::drivers::AtNetStack;
    use crate::iot::config::TOPIC_COMMANDS;
    use crate::iot::http::try_parse_http_request;
    use crate::iot::{
        handle_http_request, init_iot_state, process_mqtt_command, with_iot_state, HttpAction,
    };
    use crate::qemu_sim::iot_sim::VirtualIotAtModem;
    use gienah_hal::{FlashStorage, SystemControl};

    struct MockNorFlash {
        mem: Vec<u8>,
    }
    impl FlashStorage for MockNorFlash {
        fn driver_name(&self) -> &'static str {
            "mock-nor-flash"
        }
        fn flash_capacity_bytes(&self) -> u32 {
            4 * 1024 * 1024
        }
        fn config_sector_offsets(&self) -> (u32, u32) {
            (0x0000, 0x1000)
        }
        fn ota_region(&self) -> (u32, u32) {
            (0x2000, 512 * 1024)
        }
        fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<(), HalError> {
            let s = offset as usize;
            buf.copy_from_slice(&self.mem[s..s + buf.len()]);
            Ok(())
        }
        fn erase_sector(&mut self, sector_offset: u32) -> Result<(), HalError> {
            let s = sector_offset as usize;
            self.mem[s..s + 4096].fill(0xFF);
            Ok(())
        }
        fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), HalError> {
            let s = offset as usize;
            for (i, &b) in data.iter().enumerate() {
                self.mem[s + i] &= b;
            }
            Ok(())
        }
    }

    struct MockSys(u32);
    impl SystemControl for MockSys {
        fn random_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
            self.0
        }
        fn chip_id(&self) -> u32 {
            0x8266EE
        }
        fn cpu_freq_mhz(&self) -> u16 {
            80
        }
        fn reset_reason(&self) -> &'static str {
            "Power-On"
        }
        fn firmware_size_bytes(&self) -> u32 {
            81_920
        }
        fn apply_ota_and_reboot(&mut self, _off: u32, _sz: u32) -> Result<(), HalError> {
            Ok(())
        }
        fn reboot(&mut self) -> Result<(), HalError> {
            Ok(())
        }
    }

    let _g = OS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    gienah_kernel::scheduler::test_reset_kernel();
    device::reset_for_test();
    shell::reset_for_test();

    let _t = spawn("iot_test", 5, 2048, dummy_task, ptr::null_mut()).unwrap();
    gienah_kernel::scheduler::test_start_simulated();

    let flash = alloc::boxed::Box::leak(alloc::boxed::Box::new(MockNorFlash {
        mem: alloc::vec![0xFFu8; 32 * 1024],
    }));
    let sys = alloc::boxed::Box::leak(alloc::boxed::Box::new(MockSys(0x1234_5678)));
    let net = alloc::boxed::Box::leak(alloc::boxed::Box::new(AtNetStack::new(
        VirtualIotAtModem::new(),
        128,
    )));

    device::register_flash(flash);
    device::register_sys_control(sys);
    device::register_net(net);
    assert_eq!(device::probe_net(), PlugState::Online);

    init_iot_state();

    // 1. 5 failed logins trigger 60-second 429 lockout
    let mut resp_body = crate::iot::json::FixedStr::<768>::new();
    for i in 0..5 {
        let raw =
            b"POST /api/login HTTP/1.1\r\nContent-Length: 27\r\n\r\nusername=admin&password=bad";
        let req = try_parse_http_request(raw).unwrap();
        match handle_http_request(&req, 1_000 + i * 10, &mut resp_body) {
            HttpAction::Json { status, .. } => assert_eq!(status, 401),
            _ => panic!("expected 401"),
        }
    }
    let locked_req = try_parse_http_request(
        b"POST /api/login HTTP/1.1\r\nContent-Length: 30\r\n\r\nusername=admin&password=123456",
    )
    .unwrap();
    match handle_http_request(&locked_req, 2_000, &mut resp_body) {
        HttpAction::Json { status, .. } => assert_eq!(status, 429),
        _ => panic!("expected 429 lockout"),
    }

    // 2. After 60s lockout expires, default login succeeds and redirects to /change-password
    let (sess_tok, csrf_tok) = match handle_http_request(&locked_req, 70_000, &mut resp_body) {
        HttpAction::Json {
            status: 200,
            set_session_cookies: Some((s, c)),
            ..
        } => {
            assert!(resp_body.as_str().contains("/change-password"));
            (
                String::from(core::str::from_utf8(&s).unwrap()),
                String::from(core::str::from_utf8(&c).unwrap()),
            )
        }
        _ => panic!("expected 200 login"),
    };

    // 3. Change password (persisted to alternate ping-pong Flash sector!)
    let pwd_body = "old=123456&newpass=RustRtos2026&confirm=RustRtos2026";
    let pwd_raw = alloc::format!(
        "POST /api/password HTTP/1.1\r\nCookie: ESPSESSID={}\r\nX-CSRF-Token: {}\r\nContent-Length: {}\r\n\r\n{}",
        sess_tok,
        csrf_tok,
        pwd_body.len(),
        pwd_body
    );
    match handle_http_request(
        &try_parse_http_request(pwd_raw.as_bytes()).unwrap(),
        70_100,
        &mut resp_body,
    ) {
        HttpAction::Json { status: 200, .. } => {}
        _ => panic!("password change failed"),
    }

    // 4. Simulate power-cycle reload from NOR Flash: new password & seq=2 must survive!
    init_iot_state();
    with_iot_state(|st| {
        assert!(st.config_ready);
        assert_eq!(st.config.password_changed, 1);
        assert_eq!(st.config.seq, 2);
        assert!(st.config.verify_password("RustRtos2026"));
        st.mqtt_connected = true;
    });

    // 5. Verify MQTT downlink commands (LED, WIFI_SCAN, SELF_TEST, and duplicate commandId dedup!)
    let mut ack_b = crate::iot::json::FixedStr::<320>::new();
    let mut evt_b = crate::iot::json::FixedStr::<320>::new();
    let out1 = process_mqtt_command(
        TOPIC_COMMANDS,
        b"{\"commandId\":\"c-1\",\"type\":\"LED\",\"action\":\"SOS\"}",
        80_000,
        &mut ack_b,
        &mut evt_b,
    )
    .unwrap();
    assert!(out1.publish_status);
    assert!(ack_b.as_str().contains("\"success\":true"));
    assert!(ack_b.as_str().contains("\"ledState\":\"SOS\""));

    // Duplicate commandId `c-1` must be ignored!
    assert!(process_mqtt_command(
        TOPIC_COMMANDS,
        b"{\"commandId\":\"c-1\",\"type\":\"LED\",\"action\":\"OFF\"}",
        80_010,
        &mut ack_b,
        &mut evt_b,
    )
    .is_none());

    let _out2 = process_mqtt_command(
        TOPIC_COMMANDS,
        b"{\"commandId\":\"c-2\",\"type\":\"SELF_TEST\"}",
        80_050,
        &mut ack_b,
        &mut evt_b,
    )
    .unwrap();
    assert!(ack_b.as_str().contains("\"success\":true"));
    assert!(ack_b.as_str().contains("WiFi=OK,MQTT=OK"));
}
#[cfg(feature = "iot-base")]
#[test]
fn iot_service_selection_and_async_wifi_scan_without_broker() {
    use crate::iot::{init_iot_nonblocking, poll_iot_nonblocking, with_iot_state};
    use gienah_hal::{NetStack, SocketId, WifiApInfo, WifiStationStatus};

    static LISTEN: AtomicU32 = AtomicU32::new(0);
    static CONNECT: AtomicU32 = AtomicU32::new(0);
    static SCAN: AtomicU32 = AtomicU32::new(0);
    static LINK: AtomicU32 = AtomicU32::new(1);
    struct Net;
    impl NetStack for Net {
        fn driver_name(&self) -> &'static str {
            "iot-test"
        }
        fn probe(&mut self) -> bool {
            true
        }
        fn poll(&mut self) -> Result<(), HalError> {
            Ok(())
        }
        fn station_status(&self) -> WifiStationStatus {
            let mut state = WifiStationStatus::disconnected();
            if LINK.load(Ordering::Relaxed) != 0 {
                state.connected = true;
                state.ip = [192, 168, 4, 20];
            }
            state
        }
        fn connect_ap(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
            Err(HalError::Unsupported)
        }
        fn start_config_portal(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
            Err(HalError::Unsupported)
        }
        fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
            Ok(())
        }
        fn scan_networks(&mut self, _: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
            if SCAN.fetch_add(1, Ordering::Relaxed) == 0 {
                Err(HalError::Timeout)
            } else {
                Ok((0, 3))
            }
        }
        fn tcp_listen(&mut self, port: u16) -> Result<(), HalError> {
            assert_eq!(port, 80);
            LISTEN.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
            Ok(None)
        }
        fn tcp_connect(&mut self, _: &str, _: u16) -> Result<SocketId, HalError> {
            CONNECT.fetch_add(1, Ordering::Relaxed);
            Err(HalError::Unsupported)
        }
        fn tcp_send(&mut self, _: SocketId, _: &[u8]) -> Result<usize, HalError> {
            Err(HalError::NotAttached)
        }
        fn tcp_recv(&mut self, _: SocketId, _: &mut [u8]) -> Result<usize, HalError> {
            Ok(0)
        }
        fn tcp_is_connected(&mut self, _: SocketId) -> bool {
            false
        }
        fn tcp_close(&mut self, _: SocketId) -> Result<(), HalError> {
            Ok(())
        }
    }

    let _guard = OS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    gienah_kernel::scheduler::test_reset_kernel();
    device::reset_for_test();
    shell::reset_for_test();
    LISTEN.store(0, Ordering::Relaxed);
    CONNECT.store(0, Ordering::Relaxed);
    SCAN.store(0, Ordering::Relaxed);
    LINK.store(1, Ordering::Relaxed);
    device::register_net(alloc::boxed::Box::leak(alloc::boxed::Box::new(Net)));
    assert_eq!(device::probe_net(), PlugState::Online);

    init_iot_nonblocking("", "", "", 1883);
    // Without persistent storage/broker, the link and scan still operate.
    // The selected services, including the HTTP listener, actually run.
    with_iot_state(|st| {
        assert!(!st.config_ready);
        assert!(st.config.mqtt_host_str().is_empty());
        assert!(st.probe.trigger_scan(true));
    });
    poll_iot_nonblocking(10);
    with_iot_state(|st| assert!(st.probe.scan_in_progress()));
    poll_iot_nonblocking(20);
    with_iot_state(|st| {
        assert!(!st.probe.scan_in_progress());
        assert_eq!(st.probe.last_ap_count, 3);
        assert!(!st.mqtt_connected);
    });
    poll_iot_nonblocking(30);
    assert_eq!(SCAN.load(Ordering::Relaxed), 2);
    assert_eq!(
        LISTEN.load(Ordering::Relaxed),
        u32::from(cfg!(feature = "web"))
    );
    assert_eq!(CONNECT.load(Ordering::Relaxed), 0);

    LINK.store(0, Ordering::Relaxed);
    poll_iot_nonblocking(40);
    LINK.store(1, Ordering::Relaxed);
    poll_iot_nonblocking(50);
    assert_eq!(
        LISTEN.load(Ordering::Relaxed),
        3 * u32::from(cfg!(feature = "web"))
    );
    assert_eq!(SCAN.load(Ordering::Relaxed), 2);

    // A nested state borrow is detected even outside the task scheduler.
    assert_eq!(
        crate::iot::try_with_iot_state(|_| crate::iot::try_with_iot_state(|_| ())).unwrap(),
        Err(KernelError::WouldBlock)
    );
}

#[cfg(feature = "iot-base")]
#[test]
fn iot_config_failure_keeps_original_sequence_and_record() {
    use crate::iot::config::{load_or_init_config, save_config, DeviceConfig, CONFIG_RECORD_LEN};
    use gienah_hal::FlashStorage;
    static FAIL_READ: AtomicU32 = AtomicU32::new(0);
    static FAIL_WRITE: AtomicU32 = AtomicU32::new(0);

    struct Flash {
        sectors: [[u8; CONFIG_RECORD_LEN]; 2],
    }
    impl FlashStorage for Flash {
        fn driver_name(&self) -> &'static str {
            "fault-injection"
        }
        fn flash_capacity_bytes(&self) -> u32 {
            16 * 1024
        }
        fn config_sector_offsets(&self) -> (u32, u32) {
            (0, 4096)
        }
        fn ota_region(&self) -> (u32, u32) {
            (8192, 8192)
        }
        fn read(&mut self, at: u32, data: &mut [u8]) -> Result<(), HalError> {
            let slot = (at / 4096) as usize;
            if FAIL_READ.load(Ordering::Relaxed) & (1 << slot) != 0 {
                return Err(HalError::ProtocolError);
            }
            let start = (at % 4096) as usize;
            data.copy_from_slice(&self.sectors[slot][start..start + data.len()]);
            Ok(())
        }
        fn erase_sector(&mut self, at: u32) -> Result<(), HalError> {
            self.sectors[(at / 4096) as usize].fill(0xff);
            Ok(())
        }
        fn write(&mut self, at: u32, data: &[u8]) -> Result<(), HalError> {
            if FAIL_WRITE.load(Ordering::Relaxed) != 0 {
                return Err(HalError::ProtocolError);
            }
            self.sectors[(at / 4096) as usize][..data.len()].copy_from_slice(data);
            Ok(())
        }
    }

    let _guard = OS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    gienah_kernel::scheduler::test_reset_kernel();
    device::reset_for_test();
    let mut cfg = DeviceConfig::empty();
    cfg.seq = 17;
    cfg.set_mqtt_host("192.168.0.2");
    let old = cfg.to_record_bytes();
    assert!(save_config(&mut cfg).is_err());
    assert_eq!(cfg.seq, 17);
    assert!(!cfg.active_sector_b);
    assert!(load_or_init_config().is_err());
    device::register_flash(alloc::boxed::Box::leak(alloc::boxed::Box::new(Flash {
        sectors: [old, [0xff; CONFIG_RECORD_LEN]],
    })));
    FAIL_READ.store(2, Ordering::Relaxed); // one valid sector survives a read failure
    let loaded = load_or_init_config().unwrap();
    assert_eq!(loaded.seq, 17);
    FAIL_READ.store(3, Ordering::Relaxed);
    assert!(load_or_init_config().is_err()); // never reset an unreadable flash to defaults
    FAIL_READ.store(0, Ordering::Relaxed);
    FAIL_WRITE.store(1, Ordering::Relaxed);
    assert!(save_config(&mut cfg).is_err());
    assert_eq!(cfg.seq, 17);
    assert!(!cfg.active_sector_b);
    assert_eq!(load_or_init_config().unwrap().seq, 17);
    FAIL_WRITE.store(0, Ordering::Relaxed);
    assert!(save_config(&mut cfg).is_ok());
    assert_eq!(cfg.seq, 18);
    assert!(cfg.active_sector_b);
    assert_eq!(load_or_init_config().unwrap().seq, 18);
}

#[cfg(all(feature = "sdk-hosted", feature = "web"))]
#[test]
fn iot_sdk_http_auth_is_incremental_and_bound_to_one_client() {
    use crate::iot::{
        config::{load_or_init_config, DeviceConfig, CONFIG_RECORD_LEN},
        init_iot_nonblocking, poll_iot_nonblocking, with_iot_state,
    };
    use gienah_hal::{
        FlashStorage, NetStack, SocketId, SystemControl, WifiApInfo, WifiStationStatus,
    };

    struct Response {
        request: Vec<u8>,
        response: Vec<u8>,
        accepted: bool,
        live: bool,
        read: bool,
        closes: usize,
        attempts: usize,
        calls_this_poll: usize,
        stall: bool,
        join_attempts: usize,
        portals: usize,
        connected: bool,
    }
    static IO: StdMutex<Response> = StdMutex::new(Response {
        request: Vec::new(),
        response: Vec::new(),
        accepted: false,
        live: false,
        read: false,
        closes: 0,
        attempts: 0,
        calls_this_poll: 0,
        stall: false,
        join_attempts: 0,
        portals: 0,
        connected: true,
    });
    fn request(req: Vec<u8>) {
        let mut io = IO.lock().unwrap();
        assert!(!io.live);
        io.request = req;
        io.response.clear();
        io.accepted = false;
        io.live = true;
        io.read = false;
        io.attempts = 0;
        io.stall = false;
    }
    fn response_contains(status: &str) -> bool {
        let io = IO.lock().unwrap();
        io.response
            .windows(status.len())
            .any(|w| w == status.as_bytes())
    }
    struct HttpNet;
    impl NetStack for HttpNet {
        fn driver_name(&self) -> &'static str {
            "sdk-http-test"
        }
        fn probe(&mut self) -> bool {
            true
        }
        fn poll(&mut self) -> Result<(), HalError> {
            Ok(())
        }
        fn station_status(&self) -> WifiStationStatus {
            let mut st = WifiStationStatus::disconnected();
            st.connected = IO.lock().unwrap().connected;
            if st.connected {
                st.ip = [192, 168, 1, 2];
            }
            st
        }
        fn connect_ap(&mut self, ssid: &str, password: &str) -> Result<[u8; 4], HalError> {
            let mut io = IO.lock().unwrap();
            assert!(!io.live, "the HTTP response is still in progress");
            assert_eq!(ssid, "设备 1");
            assert_eq!(password, "pass+123&4");
            io.connected = false;
            io.join_attempts += 1;
            Ok([0; 4]) // the SDK accepted association, DHCP has not succeeded
        }
        fn start_config_portal(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
            IO.lock().unwrap().portals += 1;
            Ok([192, 168, 4, 1])
        }
        fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
            Ok(())
        }
        fn scan_networks(&mut self, _: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
            Ok((0, 0))
        }
        fn tcp_listen(&mut self, _: u16) -> Result<(), HalError> {
            Ok(())
        }
        fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
            let mut io = IO.lock().unwrap();
            if io.live && !io.accepted {
                io.accepted = true;
                Ok(Some(1))
            } else {
                Ok(None)
            }
        }
        fn tcp_connect(&mut self, _: &str, _: u16) -> Result<SocketId, HalError> {
            Err(HalError::Unsupported)
        }
        fn tcp_send(&mut self, _: SocketId, bytes: &[u8]) -> Result<usize, HalError> {
            let mut io = IO.lock().unwrap();
            if !io.live {
                return Err(HalError::NotAttached);
            }
            io.calls_this_poll += 1;
            io.attempts += 1;
            assert!(bytes.len() <= 256);
            if io.stall || io.attempts % 4 == 2 {
                return Err(HalError::Busy);
            }
            if io.attempts % 4 == 3 {
                return Ok(0);
            }
            let accepted = bytes.len().min(73);
            io.response.extend_from_slice(&bytes[..accepted]);
            Ok(accepted)
        }
        fn tcp_recv(&mut self, _: SocketId, out: &mut [u8]) -> Result<usize, HalError> {
            let mut io = IO.lock().unwrap();
            if !io.live || io.read {
                return Ok(0);
            }
            assert!(io.request.len() <= out.len());
            let n = io.request.len();
            out[..n].copy_from_slice(&io.request);
            io.read = true;
            Ok(n)
        }
        fn tcp_is_connected(&mut self, _: SocketId) -> bool {
            IO.lock().unwrap().live
        }
        fn tcp_close(&mut self, _: SocketId) -> Result<(), HalError> {
            let mut io = IO.lock().unwrap();
            io.live = false;
            io.closes += 1;
            Ok(())
        }
    }
    struct AuthFlash([[u8; CONFIG_RECORD_LEN]; 2]);
    impl FlashStorage for AuthFlash {
        fn driver_name(&self) -> &'static str {
            "sdk-http-flash"
        }
        fn flash_capacity_bytes(&self) -> u32 {
            16 * 1024
        }
        fn config_sector_offsets(&self) -> (u32, u32) {
            (0, 4096)
        }
        fn ota_region(&self) -> (u32, u32) {
            (8192, 8192)
        }
        fn erase_sector(&mut self, at: u32) -> Result<(), HalError> {
            self.0[(at / 4096) as usize].fill(0xff);
            Ok(())
        }
        fn read(&mut self, at: u32, bytes: &mut [u8]) -> Result<(), HalError> {
            let start = (at % 4096) as usize;
            bytes.copy_from_slice(&self.0[(at / 4096) as usize][start..start + bytes.len()]);
            Ok(())
        }
        fn write(&mut self, at: u32, bytes: &[u8]) -> Result<(), HalError> {
            let start = (at % 4096) as usize;
            self.0[(at / 4096) as usize][start..start + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
    }
    struct AuthSystem(u32);
    impl SystemControl for AuthSystem {
        fn random_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
            self.0
        }
        fn chip_id(&self) -> u32 {
            1
        }
        fn cpu_freq_mhz(&self) -> u16 {
            80
        }
        fn reset_reason(&self) -> &'static str {
            "test"
        }
        fn firmware_size_bytes(&self) -> u32 {
            8192
        }
        fn reboot(&mut self) -> Result<(), HalError> {
            Ok(())
        }
        fn apply_ota_and_reboot(&mut self, _: u32, _: u32) -> Result<(), HalError> {
            Ok(())
        }
    }

    let _guard = OS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    gienah_kernel::scheduler::test_reset_kernel();
    device::reset_for_test();
    shell::reset_for_test();
    let mut cfg = DeviceConfig::empty();
    cfg.seq = 1;
    cfg.salt = *b"0123456789abcdef";
    cfg.password_digest = crate::iot::crypto::derive_password(b"123456", &cfg.salt);
    device::register_flash(alloc::boxed::Box::leak(alloc::boxed::Box::new(AuthFlash(
        [cfg.to_record_bytes(), [0xff; CONFIG_RECORD_LEN]],
    ))));
    device::register_net(alloc::boxed::Box::leak(alloc::boxed::Box::new(HttpNet)));
    device::register_sys_control(alloc::boxed::Box::leak(alloc::boxed::Box::new(AuthSystem(
        42,
    ))));
    assert_eq!(device::probe_net(), PlugState::Online);
    init_iot_nonblocking("", "", "", 1883);
    fn login(user: &str) -> Vec<u8> {
        let body = alloc::format!("username={}&password=123456", user);
        alloc::format!(
            "POST /api/login HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    }
    let mut now = 0u32;
    fn poll(now: &mut u32) {
        *now += 10;
        IO.lock().unwrap().calls_this_poll = 0;
        poll_iot_nonblocking(*now);
        assert!(IO.lock().unwrap().calls_this_poll <= 2);
    }
    fn drain(now: &mut u32) {
        for _ in 0..1_000 {
            if !IO.lock().unwrap().live {
                return;
            }
            poll(now);
        }
        panic!("response did not close");
    }
    fn request_body() -> Vec<u8> {
        let io = IO.lock().unwrap();
        let header_end = io
            .response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap();
        let header = core::str::from_utf8(&io.response[..header_end]).unwrap();
        let declared = header
            .lines()
            .find_map(|line| {
                line.strip_prefix("Content-Length: ")
                    .and_then(|n| n.trim().parse::<usize>().ok())
            })
            .unwrap();
        let body = &io.response[header_end + 4..];
        assert_eq!(declared, body.len());
        body.to_vec()
    }

    request(login("wrong"));
    poll(&mut now);
    assert!(response_contains("401 Unauthorized"));
    drain(&mut now);
    request_body();

    request(login("admin"));
    poll(&mut now);
    assert!(IO.lock().unwrap().response.is_empty());
    assert!(!with_iot_state(|st| st.session_active));
    // Disconnect while a password job is still working, and then reuse ID 1.
    IO.lock().unwrap().live = false;
    poll(&mut now);
    request(login("admin"));
    for _ in 0..15 {
        poll(&mut now);
        assert!(IO.lock().unwrap().response.is_empty());
    }
    poll(&mut now);
    assert!(response_contains("200 OK"));
    assert!(with_iot_state(|st| st.session_active));
    drain(&mut now);
    request_body();

    fn password_change() -> Vec<u8> {
        let (session, csrf) = with_iot_state(|st| {
            (
                String::from(st.session_token_str()),
                String::from(st.csrf_token_str()),
            )
        });
        let body = "old=123456&newpass=RustRTOS2026&confirm=RustRTOS2026";
        alloc::format!("POST /api/password HTTP/1.1\r\nCookie: ESPSESSID={}\r\nX-CSRF-Token: {}\r\nContent-Length: {}\r\n\r\n{}",
            session, csrf, body.len(), body).into_bytes()
    }
    request(password_change());
    for _ in 0..5 {
        poll(&mut now);
    }
    with_iot_state(|st| st.session_active = false);
    for _ in 5..16 {
        poll(&mut now);
    }
    assert!(response_contains("401 Unauthorized"));
    drain(&mut now);
    assert_eq!(load_or_init_config().unwrap().seq, 1);

    request(login("admin"));
    for _ in 0..16 {
        poll(&mut now);
    }
    assert!(response_contains("200 OK"));
    drain(&mut now);
    request(password_change());
    for _ in 0..31 {
        poll(&mut now);
        assert!(IO.lock().unwrap().response.is_empty());
    }
    poll(&mut now);
    assert!(response_contains("200 OK"));
    let cfg = load_or_init_config().unwrap();
    assert_eq!(cfg.seq, 2);
    assert!(cfg.verify_password("RustRTOS2026"));
    assert!(!cfg.verify_password("123456"));
    drain(&mut now);
    // No retries of a partially transmitted response may run the password
    // mutation a second time.
    assert_eq!(load_or_init_config().unwrap().seq, 2);
    request_body();

    fn dashboard() -> Vec<u8> {
        let session = with_iot_state(|st| String::from(st.session_token_str()));
        alloc::format!(
            "GET / HTTP/1.1\r\nAccept-Encoding: gzip\r\nCookie: ESPSESSID={}\r\n\r\n",
            session
        )
        .into_bytes()
    }
    let initial_visits = with_iot_state(|st| st.page_visits);
    request(dashboard());
    poll(&mut now);
    assert!(IO.lock().unwrap().live);
    drain(&mut now);
    let data = request_body();
    let mut expected = Vec::new();
    for asset in [
        &crate::iot::ui_assets::UI_HEAD_GZ,
        &crate::iot::ui_assets::UI_DASHBOARD_BODY_GZ,
    ] {
        let mut chunk = [0; 128];
        let mut offset = 0;
        while offset < asset.byte_len {
            let n = asset.read_chunk(offset, &mut chunk);
            assert!(n > 0);
            offset += n;
            expected.extend_from_slice(&chunk[..n]);
        }
    }
    assert_eq!(data, expected);
    assert_eq!(with_iot_state(|st| st.page_visits), initial_visits + 1);

    // Abort a stalled response after the no-progress deadline. Even though it
    // sends no bytes, the accepted request's page counter changes just once.
    request(dashboard());
    IO.lock().unwrap().stall = true;
    poll(&mut now);
    assert!(IO.lock().unwrap().live);
    let start = now;
    drain(&mut now);
    assert_eq!(now.wrapping_sub(start), 3_000);
    assert!(IO.lock().unwrap().response.is_empty());
    assert_eq!(with_iot_state(|st| st.page_visits), initial_visits + 2);

    // A peer reset midway through a large reply cancels the old cursor.
    // A new socket with the same ID receives its own full, unpolluted reply.
    request(dashboard());
    poll(&mut now);
    assert!(IO.lock().unwrap().live);
    IO.lock().unwrap().live = false;
    poll(&mut now);
    assert_eq!(with_iot_state(|st| st.page_visits), initial_visits + 3);
    request(dashboard());
    drain(&mut now);
    assert_eq!(request_body(), expected);
    assert_eq!(with_iot_state(|st| st.page_visits), initial_visits + 4);
    // Persist once, even while short writes hold the response open longer
    // than the reconnect grace period. No usable IP must restore setup mode.
    let (cookie, csrf) = with_iot_state(|st| {
        (
            String::from(st.session_token_str()),
            String::from(st.csrf_token_str()),
        )
    });
    let body = "ssid=%E8%AE%BE%E5%A4%87+1&password=pass%2B123%264";
    request(alloc::format!("POST /api/wifi HTTP/1.1\r\nCookie: ESPSESSID={}\r\nX-CSRF-Token: {}\r\nContent-Length: {}\r\n\r\n{}",
        cookie,csrf,body.len(),body).into_bytes());
    IO.lock().unwrap().stall = true;
    for _ in 0..75 {
        poll(&mut now);
    }
    let saved = load_or_init_config().unwrap();
    assert_eq!(saved.seq, 3);
    assert_eq!(saved.wifi_ssid_str(), "设备 1");
    assert_eq!(saved.wifi_pass_str(), "pass+123&4");
    assert_eq!(IO.lock().unwrap().join_attempts, 0);
    IO.lock().unwrap().stall = false;
    drain(&mut now);
    assert!(response_contains("200 OK"));
    assert_eq!(request_body(), br#"{"ok":true}"#);
    for _ in 0..50 {
        poll(&mut now);
    }
    assert_eq!(IO.lock().unwrap().join_attempts, 0);
    poll(&mut now);
    assert_eq!(IO.lock().unwrap().join_attempts, 1);
    now += 20_000;
    poll(&mut now);
    assert_eq!(IO.lock().unwrap().portals, 1);
    assert_eq!(load_or_init_config().unwrap().seq, 3);
}
#[cfg(all(feature = "sdk-hosted", feature = "mqtt"))]
#[test]
fn iot_sdk_mqtt_backpressure_preserves_packet_and_command_boundaries() {
    use crate::iot::{
        config::{
            TOPIC_ACK, TOPIC_COMMANDS, TOPIC_EVENTS, TOPIC_STATUS, TOPIC_VISITS, TOPIC_WIFI_SCAN,
        },
        init_iot_nonblocking,
        mqtt::{decode_remaining_len, encode_publish, parse_packet, InboundMqttPacket},
        poll_iot_nonblocking, with_iot_state,
    };
    use gienah_hal::{NetStack, SocketId, WifiApInfo, WifiStationStatus};

    struct Broker {
        live: bool,
        wifi_connected: bool,
        station_ip: [u8; 4],
        attempts: usize,
        connects: usize,
        closes: usize,
        tx: Vec<u8>,
        rx: Vec<u8>,
        topics: Vec<(String, Vec<u8>)>,
        sends: usize,
        calls_this_poll: usize,
        stall: bool,
        pings: usize,
        respond_ping: bool,
        http_live: bool,
        http_accepted: bool,
        http_rx: Vec<u8>,
        http_tx: Vec<u8>,
        http_calls: usize,
    }
    static IO: StdMutex<Broker> = StdMutex::new(Broker {
        live: false,
        wifi_connected: true,
        station_ip: [192, 168, 1, 2],
        attempts: 0,
        connects: 0,
        closes: 0,
        tx: Vec::new(),
        rx: Vec::new(),
        topics: Vec::new(),
        sends: 0,
        calls_this_poll: 0,
        stall: false,
        pings: 0,
        respond_ping: true,
        http_live: false,
        http_accepted: false,
        http_rx: Vec::new(),
        http_tx: Vec::new(),
        http_calls: 0,
    });
    struct SdkNet;
    impl NetStack for SdkNet {
        fn driver_name(&self) -> &'static str {
            "sdk-broker-test"
        }
        fn probe(&mut self) -> bool {
            true
        }
        fn poll(&mut self) -> Result<(), HalError> {
            Ok(())
        }
        fn station_status(&self) -> WifiStationStatus {
            let io = IO.lock().unwrap();
            let mut st = WifiStationStatus::disconnected();
            if io.wifi_connected {
                st.connected = true;
                st.ip = io.station_ip;
            }
            st
        }
        fn connect_ap(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
            Err(HalError::Unsupported)
        }
        fn start_config_portal(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
            Err(HalError::Unsupported)
        }
        fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
            Ok(())
        }
        fn scan_networks(&mut self, _: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
            Ok((0, 3))
        }
        fn tcp_listen(&mut self, _: u16) -> Result<(), HalError> {
            Ok(())
        }
        fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
            let mut io = IO.lock().unwrap();
            if io.http_live && !io.http_accepted {
                io.http_accepted = true;
                Ok(Some(1))
            } else {
                Ok(None)
            }
        }
        fn tcp_connect(&mut self, _: &str, port: u16) -> Result<SocketId, HalError> {
            assert_eq!(port, 1883);
            let mut io = IO.lock().unwrap();
            assert!(!io.live && io.wifi_connected);
            io.attempts += 1;
            io.live = true;
            io.tx.clear();
            io.rx.clear();
            Ok(2)
        }
        fn tcp_send(&mut self, sock: SocketId, bytes: &[u8]) -> Result<usize, HalError> {
            let mut io = IO.lock().unwrap();
            if sock == 1 {
                assert!(io.http_live && bytes.len() <= 256);
                io.http_calls += 1;
                let n = bytes.len().min(81);
                io.http_tx.extend_from_slice(&bytes[..n]);
                return Ok(n);
            }
            assert_eq!(sock, 2);
            assert!(io.live && bytes.len() <= 512);
            io.calls_this_poll += 1;
            io.sends += 1;
            if io.stall || io.sends % 4 == 2 {
                return Err(HalError::Busy);
            }
            if io.sends % 4 == 3 {
                return Ok(0);
            }
            let n = bytes.len().min(53);
            io.tx.extend_from_slice(&bytes[..n]);
            loop {
                if io.tx.len() < 2 {
                    break;
                }
                let Some((remaining, size)) = decode_remaining_len(&io.tx[1..]).unwrap() else {
                    break;
                };
                let length = 1 + size + remaining;
                if io.tx.len() < length {
                    break;
                }
                let frame: Vec<u8> = io.tx.drain(..length).collect();
                match frame[0] & 0xf0 {
                    0x10 => {
                        io.connects += 1;
                        io.rx.extend_from_slice(&[0x20, 2, 0, 0]);
                    }
                    0x80 => io.rx.extend_from_slice(&[0x90, 3, 0, 1, 0]),
                    0x30 => {
                        let InboundMqttPacket::Publish { topic, payload } =
                            parse_packet(&frame).unwrap()
                        else {
                            panic!("partial frame treated as complete");
                        };
                        io.topics.push((String::from(topic), payload.to_vec()));
                    }
                    0xc0 => {
                        io.pings += 1;
                        if io.respond_ping {
                            io.rx.extend_from_slice(&[0xd0, 0]);
                        }
                    }
                    0xe0 => {}
                    _ => panic!("unexpected MQTT frame"),
                }
            }
            Ok(n)
        }
        fn tcp_recv(&mut self, sock: SocketId, out: &mut [u8]) -> Result<usize, HalError> {
            let mut io = IO.lock().unwrap();
            let source = if sock == 1 {
                &mut io.http_rx
            } else {
                &mut io.rx
            };
            let n = out
                .len()
                .min(source.len())
                .min(if sock == 1 { 79 } else { 7 });
            out[..n].copy_from_slice(&source[..n]);
            source.drain(..n);
            Ok(n)
        }
        fn tcp_is_connected(&mut self, sock: SocketId) -> bool {
            let io = IO.lock().unwrap();
            if sock == 1 {
                io.http_live
            } else {
                io.live
            }
        }
        fn tcp_close(&mut self, sock: SocketId) -> Result<(), HalError> {
            let mut io = IO.lock().unwrap();
            if sock == 1 {
                io.http_live = false;
            } else {
                io.live = false;
                io.tx.clear();
                io.rx.clear();
                io.closes += 1;
            }
            Ok(())
        }
    }

    let _guard = OS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    gienah_kernel::scheduler::test_reset_kernel();
    device::reset_for_test();
    #[cfg(feature = "shell")]
    shell::reset_for_test();
    device::register_net(alloc::boxed::Box::leak(alloc::boxed::Box::new(SdkNet)));
    assert_eq!(device::probe_net(), PlugState::Online);
    init_iot_nonblocking("", "", "", 1883);
    with_iot_state(|st| {
        st.config_ready = true;
        st.config.set_mqtt_host("192.168.1.10");
        st.config.mqtt_port = 1883;
    });
    #[cfg(feature = "web")]
    {
        let mut io = IO.lock().unwrap();
        io.http_live = true;
        io.http_rx
            .extend_from_slice(b"GET /login HTTP/1.1\r\nAccept-Encoding: gzip\r\n\r\n");
    }
    let mut now = 0u32;
    fn poll(now: &mut u32) {
        *now += 10;
        {
            let mut io = IO.lock().unwrap();
            io.calls_this_poll = 0;
            io.http_calls = 0;
        }
        poll_iot_nonblocking(*now);
        let io = IO.lock().unwrap();
        assert!(io.calls_this_poll <= 1 && io.http_calls <= 2);
    }
    // Finish CONNECT, fragmented CONNACK/SUBACK, four birth messages and the
    // concurrently active large HTTP response without multiple connect attempts.
    for _ in 0..500 {
        poll(&mut now);
    }
    assert!(with_iot_state(|st| st.mqtt_connected));
    {
        let io = IO.lock().unwrap();
        assert_eq!(io.connects, 1);
        assert_eq!(
            io.topics.iter().filter(|(t, _)| t == TOPIC_STATUS).count(),
            1
        );
        assert_eq!(
            io.topics.iter().filter(|(t, _)| t == TOPIC_VISITS).count(),
            1
        );
        assert_eq!(
            io.topics.iter().filter(|(t, _)| t == TOPIC_EVENTS).count(),
            1
        );
        #[cfg(feature = "web")]
        {
            assert!(!io.http_live);
            let end = io
                .http_tx
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .unwrap();
            assert!(core::str::from_utf8(&io.http_tx[..end])
                .unwrap()
                .contains("200 OK"));
            assert_eq!(
                io.http_tx.len() - end - 4,
                crate::iot::ui_assets::UI_HEAD_GZ.byte_len
                    + crate::iot::ui_assets::UI_LOGIN_BODY_GZ.byte_len
            );
        }
    }
    fn inject(payload: &[u8]) {
        let mut encoded = [0; 256];
        let len = encode_publish(TOPIC_COMMANDS, payload, false, &mut encoded).unwrap();
        IO.lock().unwrap().rx.extend_from_slice(&encoded[..len]);
    }
    let led = b"{\"commandId\":\"a1\",\"type\":\"LED\",\"action\":\"SOS\"}";
    inject(led);
    inject(led);
    inject(b"{\"commandId\":\"a2\",\"type\":\"WIFI_SCAN\"}");
    for _ in 0..300 {
        poll(&mut now);
    }
    assert_eq!(with_iot_state(|st| st.led.state_name()), "SOS");
    assert_eq!(with_iot_state(|st| st.probe.last_ap_count), 3);
    {
        let io = IO.lock().unwrap();
        assert_eq!(io.connects, 1);
        let acks: Vec<_> = io.topics.iter().filter(|(t, _)| t == TOPIC_ACK).collect();
        assert_eq!(acks.len(), 2);
        assert!(core::str::from_utf8(&acks[0].1)
            .unwrap()
            .contains("\"commandId\":\"a1\""));
        assert!(core::str::from_utf8(&acks[1].1)
            .unwrap()
            .contains("\"commandId\":\"a2\""));
        assert_eq!(
            io.topics
                .iter()
                .filter(|(t, _)| t == TOPIC_WIFI_SCAN)
                .count(),
            1
        );
    }

    // An unresponsive peer cannot hold a partly transmitted packet forever.
    inject(b"{\"commandId\":\"a3\",\"type\":\"LED\",\"action\":\"OFF\"}");
    for _ in 0..100 {
        poll(&mut now);
        if with_iot_state(|st| st.led.state_name() == "OFF") {
            IO.lock().unwrap().stall = true;
            break;
        }
    }
    let previous_connects = IO.lock().unwrap().connects;
    let previous_closes = IO.lock().unwrap().closes;
    for _ in 0..320 {
        poll(&mut now);
        if IO.lock().unwrap().closes > previous_closes {
            break;
        }
    }
    {
        let mut io = IO.lock().unwrap();
        assert_eq!(io.closes, previous_closes + 1);
        io.stall = false;
    }
    for _ in 0..500 {
        poll(&mut now);
    }
    assert_eq!(IO.lock().unwrap().connects, previous_connects + 1);
    assert!(with_iot_state(|st| st.mqtt_connected));

    let (old_pings, old_closes) = {
        let mut io = IO.lock().unwrap();
        io.respond_ping = false;
        (io.pings, io.closes)
    };
    now = now.wrapping_add(12_001);
    for _ in 0..100 {
        poll(&mut now);
        if IO.lock().unwrap().pings > old_pings {
            break;
        }
    }
    assert_eq!(IO.lock().unwrap().pings, old_pings + 1);
    // An accepted PINGREQ without a PINGRESP has a finite deadline.
    now = now.wrapping_add(8_001);
    poll(&mut now);
    assert_eq!(IO.lock().unwrap().closes, old_closes + 1);
    assert!(!with_iot_state(|st| st.mqtt_connected));

    // A Wi-Fi outage must cancel even the first broker backoff. Resume on
    // the first worker tick that sees a fresh IP lease, well before 250 ms.
    let old_attempts = {
        let mut io = IO.lock().unwrap();
        io.wifi_connected = false;
        io.respond_ping = true;
        io.attempts
    };
    for _ in 0..4 {
        poll(&mut now);
    }
    assert_eq!(IO.lock().unwrap().attempts, old_attempts);
    IO.lock().unwrap().wifi_connected = true;
    poll(&mut now);
    assert_eq!(IO.lock().unwrap().attempts, old_attempts + 1);
    for _ in 0..150 {
        poll(&mut now);
    }
    assert!(with_iot_state(|st| st.mqtt_connected));

    // DHCP can assign a different IP without a down snapshot. Dispose of
    // the old TCP connection before sending any packet on the new route.
    let (old_attempts, old_closes) = {
        let mut io = IO.lock().unwrap();
        io.station_ip = [192, 168, 1, 3];
        (io.attempts, io.closes)
    };
    poll(&mut now);
    assert!(!with_iot_state(|st| st.mqtt_connected));
    {
        let io = IO.lock().unwrap();
        assert_eq!(io.closes, old_closes + 1);
        assert_eq!(io.attempts, old_attempts);
        assert!(!io.live);
    }
    poll(&mut now);
    assert_eq!(IO.lock().unwrap().attempts, old_attempts + 1);
    for _ in 0..150 {
        poll(&mut now);
    }
    assert!(with_iot_state(|st| st.mqtt_connected));
}
