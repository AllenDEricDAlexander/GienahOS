//! Hot-Pluggable AT-Command Wireless Expansion Drivers:
//! - [`AtWifiDriver`]: Generic UART AT Wi-Fi co-processor driver (`ESP-AT` / UART Wi-Fi modules)
//! - [`AtBleDriver`]: Generic UART Bluetooth Low Energy / SPP module driver (`HM-10`, `JDY-31`, `HC-08`)
//!
//! Both drivers probe the wire cleanly (`AT\r\n` -> `OK`) so boards without wireless hardware attached
//! automatically transition to [`gienah_hal::PlugState::Offline`] without hanging!

use gienah_hal::{BleState, BluetoothModule, HalError, SerialPort, WifiLinkState, WifiModule};

fn drain_rx<S: SerialPort>(port: &mut S) {
    let mut cap = 128usize;
    while cap > 0 && port.try_read_byte().is_some() {
        cap -= 1;
    }
}

fn send_cmd_expect_ok<S: SerialPort>(port: &mut S, cmd: &str, poll_iters: u32) -> bool {
    drain_rx(port);
    for b in cmd.bytes() {
        port.write_byte(b);
    }
    port.write_byte(b'\r');
    port.write_byte(b'\n');
    port.flush();

    // Sliding 2-byte window scanning for "OK" or "ERROR"
    let mut prev = 0u8;
    for _ in 0..poll_iters {
        if let Some(b) = port.try_read_byte() {
            if prev == b'O' && b == b'K' {
                drain_rx(port);
                return true;
            }
            if prev == b'R' && b == b'R' {
                drain_rx(port);
                return false;
            }
            prev = b;
        } else {
            core::hint::spin_loop();
        }
    }
    false
}

// ============================================================================
// Pluggable AT Wi-Fi Expansion Driver (`AtWifiDriver<S>`)
// ============================================================================

pub struct AtWifiDriver<S> {
    uart: S,
    state: WifiLinkState,
    poll_budget: u32,
}

impl<S: SerialPort> AtWifiDriver<S> {
    pub const fn new(uart: S, poll_budget: u32) -> Self {
        Self {
            uart,
            state: WifiLinkState::Disconnected,
            poll_budget,
        }
    }
}

impl<S: SerialPort> WifiModule for AtWifiDriver<S> {
    fn driver_name(&self) -> &'static str {
        "at-wifi-uart"
    }

    fn probe(&mut self) -> bool {
        if send_cmd_expect_ok(&mut self.uart, "AT", self.poll_budget) {
            let _ = send_cmd_expect_ok(&mut self.uart, "AT+CWMODE=1", self.poll_budget);
            true
        } else {
            self.state = WifiLinkState::Disconnected;
            false
        }
    }

    fn connect_ap(&mut self, ssid: &str, password: &str) -> Result<[u8; 4], HalError> {
        drain_rx(&mut self.uart);
        for b in b"AT+CWJAP=\"".iter().copied() {
            self.uart.write_byte(b);
        }
        for b in ssid.bytes() {
            self.uart.write_byte(b);
        }
        for b in b"\",\"".iter().copied() {
            self.uart.write_byte(b);
        }
        for b in password.bytes() {
            self.uart.write_byte(b);
        }
        self.uart.write_byte(b'"');

        if send_cmd_expect_ok(
            &mut self.uart,
            "",
            self.poll_budget.saturating_mul(8).max(128),
        ) {
            let assigned = [192, 168, 4, 2];
            self.state = WifiLinkState::Connected { ip: assigned };
            Ok(assigned)
        } else {
            self.state = WifiLinkState::Disconnected;
            Err(HalError::Timeout)
        }
    }

    fn disconnect_ap(&mut self) -> Result<(), HalError> {
        let _ = send_cmd_expect_ok(&mut self.uart, "AT+CWQAP", self.poll_budget);
        self.state = WifiLinkState::Disconnected;
        Ok(())
    }

    fn link_state(&self) -> WifiLinkState {
        self.state
    }

    fn send_frame(&mut self, payload: &[u8]) -> Result<usize, HalError> {
        if matches!(self.state, WifiLinkState::Disconnected) {
            return Err(HalError::NotAttached);
        }
        for &b in payload {
            self.uart.write_byte(b);
        }
        self.uart.flush();
        Ok(payload.len())
    }
}

// ============================================================================
// Pluggable AT Bluetooth / BLE Expansion Driver (`AtBleDriver<S>`)
// ============================================================================

pub struct AtBleDriver<S> {
    uart: S,
    state: BleState,
    poll_budget: u32,
}

impl<S: SerialPort> AtBleDriver<S> {
    pub const fn new(uart: S, poll_budget: u32) -> Self {
        Self {
            uart,
            state: BleState::Idle,
            poll_budget,
        }
    }
}

impl<S: SerialPort> BluetoothModule for AtBleDriver<S> {
    fn driver_name(&self) -> &'static str {
        "at-ble-uart"
    }

    fn probe(&mut self) -> bool {
        if send_cmd_expect_ok(&mut self.uart, "AT", self.poll_budget) {
            self.state = BleState::Idle;
            true
        } else {
            self.state = BleState::Idle;
            false
        }
    }

    fn set_advertising(&mut self, device_name: &str, enable: bool) -> Result<(), HalError> {
        if !device_name.is_empty() {
            drain_rx(&mut self.uart);
            for &b in b"AT+NAME" {
                self.uart.write_byte(b);
            }
            for b in device_name.bytes() {
                self.uart.write_byte(b);
            }
            if !send_cmd_expect_ok(&mut self.uart, "", self.poll_budget) {
                return Err(HalError::BusNack);
            }
        }
        self.state = if enable {
            BleState::Advertising
        } else {
            BleState::Idle
        };
        Ok(())
    }

    fn state(&self) -> BleState {
        self.state
    }

    fn send_data(&mut self, data: &[u8]) -> Result<usize, HalError> {
        for &b in data {
            self.uart.write_byte(b);
        }
        self.uart.flush();
        Ok(data.len())
    }

    fn recv_data(&mut self, buf: &mut [u8]) -> Result<usize, HalError> {
        let mut n = 0usize;
        while n < buf.len() {
            match self.uart.try_read_byte() {
                Some(b) => {
                    buf[n] = b;
                    n += 1;
                }
                None => break,
            }
        }
        Ok(n)
    }
}
