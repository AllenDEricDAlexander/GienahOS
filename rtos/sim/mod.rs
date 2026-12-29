//! Virtual Hot-Pluggable Bus & Radio Responders for QEMU System Emulation (`gienah_os::qemu_sim`).
//!
//! When running real Xtensa LX106 (`qemu-system-xtensa -M lx60-nommu -cpu lx106`) or ARM Cortex-M3
//! (`qemu-system-arm -M lm3s6965evb`) binaries inside QEMU, external I2C wires and secondary AT-modem
//! UARTs can be backed by these deterministic virtual transceivers, complete with runtime hot-plug
//! / hot-unplug toggling via the `plug` Shell command!

#[cfg(feature = "shell")]
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};

use gienah_hal::{HalError, I2cBus, SerialRead, SerialWrite};

#[cfg(feature = "qemu-link")]
pub mod panel_link;

#[cfg(feature = "shell")]
use crate::{device, shell};

static SIM_OLED_ATTACHED: AtomicBool = AtomicBool::new(true);
static SIM_WIFI_ATTACHED: AtomicBool = AtomicBool::new(true);
static SIM_BLE_ATTACHED: AtomicBool = AtomicBool::new(true);

#[cfg(target_arch = "arm")]
pub mod w25q128;

/// Virtual I2C Bus simulating an `SSD1306` OLED at `0x3C` (hot-pluggable via `SIM_OLED_ATTACHED`)
/// and either a BME280 at 0x76 or a read-only 24C02 fixture at 0x50.
pub struct VirtualI2cBus {
    pub oled_writes: u32,
    eeprom: bool,
}

impl VirtualI2cBus {
    pub const fn new() -> Self {
        Self {
            oled_writes: 0,
            eeprom: false,
        }
    }

    pub const fn with_24c02() -> Self {
        Self {
            oled_writes: 0,
            eeprom: true,
        }
    }
}

impl Default for VirtualI2cBus {
    fn default() -> Self {
        Self::new()
    }
}

impl I2cBus for VirtualI2cBus {
    fn write(&mut self, addr7: u8, bytes: &[u8]) -> Result<(), HalError> {
        match addr7 {
            0x3C if SIM_OLED_ATTACHED.load(Ordering::Relaxed) => {
                self.oled_writes = self.oled_writes.wrapping_add(1);
                Ok(())
            }
            0x76 if !self.eeprom => Ok(()),
            0x50 if self.eeprom && bytes.len() <= 1 => Ok(()),
            _ => Err(HalError::BusNack),
        }
    }

    fn read(&mut self, addr7: u8, buffer: &mut [u8]) -> Result<(), HalError> {
        if addr7 == 0x50 && self.eeprom {
            buffer.fill(0xff);
            Ok(())
        } else if addr7 == 0x76 && !self.eeprom {
            for (i, b) in buffer.iter_mut().enumerate() {
                *b = 0x60_u8.wrapping_add(i as u8);
            }
            Ok(())
        } else {
            Err(HalError::BusNack)
        }
    }

    fn write_read(&mut self, addr7: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError> {
        self.write(addr7, wr)?;
        self.read(addr7, rd)
    }
}

/// Virtual AT-modem UART responder controlled by an `AtomicBool` hot-plug switch.
pub struct VirtualAtUart {
    is_wifi: bool,
    rx_ring: [u8; 32],
    head: usize,
    len: usize,
}

impl VirtualAtUart {
    pub const fn new_wifi() -> Self {
        Self {
            is_wifi: true,
            rx_ring: [0; 32],
            head: 0,
            len: 0,
        }
    }

    pub const fn new_ble() -> Self {
        Self {
            is_wifi: false,
            rx_ring: [0; 32],
            head: 0,
            len: 0,
        }
    }

    #[inline]
    fn is_attached(&self) -> bool {
        if self.is_wifi {
            SIM_WIFI_ATTACHED.load(Ordering::Relaxed)
        } else {
            SIM_BLE_ATTACHED.load(Ordering::Relaxed)
        }
    }

    fn push_rx(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.len < self.rx_ring.len() {
                let idx = (self.head + self.len) % self.rx_ring.len();
                self.rx_ring[idx] = b;
                self.len += 1;
            }
        }
    }
}

impl SerialWrite for VirtualAtUart {
    fn write_byte(&mut self, byte: u8) {
        if self.is_attached() && byte == b'\n' {
            self.push_rx(b"\r\nOK\r\n");
        }
    }

    fn flush(&mut self) {}
}

impl SerialRead for VirtualAtUart {
    fn try_read_byte(&mut self) -> Option<u8> {
        if !self.is_attached() || self.len == 0 {
            self.len = 0;
            return None;
        }
        let b = self.rx_ring[self.head];
        self.head = (self.head + 1) % self.rx_ring.len();
        self.len -= 1;
        Some(b)
    }
}

#[cfg(feature = "shell")]
fn cmd_plug(args: &str, out: &mut dyn Write) {
    let trimmed = args.trim();
    let (dev, state_s) = match trimmed.find(' ') {
        Some(i) => (
            trimmed.get(..i).unwrap_or(""),
            trimmed.get(i + 1..).unwrap_or("").trim(),
        ),
        None => (trimmed, ""),
    };
    let on = match state_s {
        "on" | "1" | "plug" => true,
        "off" | "0" | "unplug" => false,
        _ => {
            let _ = writeln!(out, "Usage: plug <oled|wifi|ble> <on|off>");
            return;
        }
    };
    match dev {
        "oled" | "disp" => SIM_OLED_ATTACHED.store(on, Ordering::Relaxed),
        "wifi" => SIM_WIFI_ATTACHED.store(on, Ordering::Relaxed),
        "ble" => SIM_BLE_ATTACHED.store(on, Ordering::Relaxed),
        _ => {
            let _ = writeln!(out, "Target must be one of: oled, wifi, ble");
            return;
        }
    }
    let (d, w, b) = device::probe_all();
    let _ = writeln!(
        out,
        "Simulated hot-{} '{}': disp0={}, wifi0={}, ble0={}",
        if on { "plug" } else { "unplug" },
        dev,
        d.as_str(),
        w.as_str(),
        b.as_str()
    );
}

/// Register the `plug <oled|wifi|ble> <on|off>` command in QEMU simulation builds.
#[cfg(feature = "shell")]
pub fn register_qemu_plug_command() {
    let _ = shell::register_command(
        "plug",
        "Simulate hot-plug/unplug: plug <oled|wifi|ble> <on|off>",
        cmd_plug,
    );
}

// ============================================================================
// QEMU Full-Stack Virtual ESP-AT Network, Moquette MQTT Broker & OTA Server
// ============================================================================

#[cfg(feature = "iot-base")]
pub mod iot_sim;

#[cfg(all(
    feature = "qemu",
    feature = "shell",
    feature = "alloc",
    not(feature = "demo"),
    not(feature = "iot-base")
))]
pub(crate) mod rtos;
