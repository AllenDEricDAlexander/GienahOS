use super::*;
#[cfg(feature = "panel-link")]
#[path = "qemu/capture.rs"]
mod capture;
#[cfg(feature = "panel")]
#[path = "qemu/io.rs"]
mod io;
#[cfg(feature = "panel")]
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU8, Ordering};
use cortex_m::singleton;
use gienah_os::qemu_sim::{
    w25q128::{ChipSelect, NorSpi},
    VirtualI2cBus,
};
use gienah_stm32f1_hal::{Stm32Adc1, Stm32GpioBank, Stm32Tim2Pwm, Stm32Uart1};
#[cfg(feature = "panel")]
pub use io::{Inputs, Lights, Rtc, Touch};

pub struct Pin(bool);

impl OutputPin for Pin {
    fn set_low(&mut self) {
        self.0 = false;
    }
    fn set_high(&mut self) {
        self.0 = true;
    }
}
impl StatefulOutputPin for Pin {
    fn is_set_high(&self) -> bool {
        self.0
    }
}
impl InputPin for Pin {
    fn is_high(&self) -> bool {
        self.0
    }
}

#[cfg(feature = "tft-display")]
pub const TFT_BUS: &str = "simulated GRAM";

#[cfg(feature = "tft-display")]
pub struct Lcd {
    #[cfg(feature = "panel-link")]
    capture: capture::Capture,
}

#[cfg(feature = "panel-link")]
impl Lcd {
    pub(super) fn capture(&mut self) -> Result<u32, HalError> {
        self.capture.arm()
    }
}

#[cfg(feature = "tft-display")]
impl tft::Panel for Lcd {
    fn show(&mut self, _: u8, draw: impl FnOnce(&mut dyn FnMut(u16, u16))) -> Result<(), HalError> {
        #[cfg(feature = "panel-link")]
        self.capture.abort();
        let mut pixels = 0usize;
        draw(&mut |_, n| pixels += usize::from(n));
        if pixels != 480 * 320 {
            return Err(HalError::InvalidChannel);
        }
        Ok(())
    }

    fn update(&mut self, draw: impl FnOnce(&mut tft::Blit<'_>)) -> Result<(), HalError> {
        let mut pixels = 0usize;
        draw(&mut |x, y, w, data| {
            assert!(w != 0 && x < 480 && w <= 480 - x && y < 320);
            assert!(data.len() % w as usize == 0 && data.len() / w as usize <= (320 - y) as usize);
            core::hint::black_box(data);
            #[cfg(feature = "panel-link")]
            self.capture.tile(x, y, w, data);
            pixels += data.len();
        });
        assert!((1..=2304).contains(&pixels));
        Ok(())
    }

    fn backlight(&mut self, _on: bool) {
        #[cfg(feature = "panel-link")]
        if !_on {
            self.capture.abort();
        }
    }
}

#[cfg(feature = "panel")]
static KEYS: AtomicU8 = AtomicU8::new(0);

#[cfg(feature = "panel")]
const LIGHT_DISCONNECTED: u16 = u16::MAX;
#[cfg(feature = "panel")]
static LIGHT_RAW: AtomicU16 = AtomicU16::new(1200);

#[cfg(feature = "panel")]
pub struct Light;

#[cfg(feature = "panel")]
impl gienah_panel::sensing::Light for Light {
    fn read_raw(&mut self) -> Result<u16, HalError> {
        match LIGHT_RAW.load(Ordering::Relaxed) {
            LIGHT_DISCONNECTED => Err(HalError::NotAttached),
            raw => Ok(raw),
        }
    }
}

// Low bit is the connection state. Advance the upper bits on disconnect
// so that even a rapid off/on transition makes the virtual sensor restart
// in its power-on state on the next I2C transaction.
#[cfg(feature = "panel")]
static MPU_LINK: AtomicU32 = AtomicU32::new(1);

// Initial motion sample (0) preserves the existing driver fixture. The six
// remaining poses are static, with deliberate zero-g offsets and scale error.
#[cfg(feature = "panel")]
static MPU_POSE: AtomicU8 = AtomicU8::new(0);

#[cfg(feature = "panel")]
struct PanelI2cBus {
    peers: VirtualI2cBus,
    mpu: [u8; 0x80],
    mpu_link: u32,
    mpu_pointer: usize,
    eeprom_records: [u8; 192],
    eeprom_pointer: u8,
}

#[cfg(feature = "panel")]
impl PanelI2cBus {
    const MPU_ADDRESS: u8 = 0x68;
    const EEPROM_ADDRESS: u8 = 0x50;

    const fn reset_mpu() -> [u8; 0x80] {
        let mut registers = [0; 0x80];
        registers[0x75] = Self::MPU_ADDRESS; // WHO_AM_I
        registers[0x6b] = 0x40; // PWR_MGMT_1: sleep after reset

        registers
    }

    const fn new() -> Self {
        Self {
            peers: VirtualI2cBus::with_24c02(),
            mpu: Self::reset_mpu(),
            mpu_link: 1,
            mpu_pointer: 0,
            eeprom_records: [0xff; 192],
            eeprom_pointer: 0,
        }
    }

    fn check_mpu(&mut self) -> Result<(), HalError> {
        let link = MPU_LINK.load(Ordering::Relaxed);
        if link & 1 == 0 {
            return Err(HalError::BusNack);
        }
        if self.mpu_link != link {
            self.mpu = Self::reset_mpu();
            self.mpu_pointer = 0;
            self.mpu_link = link;
        }
        Ok(())
    }

    fn refresh_measurements(&mut self) {
        // ACCEL XYZ ±2 g, temperature, GYRO XYZ ±2000 deg/s. The static
        // offset is approximately (+24, -35, -150) mg, scale factors
        // (0.98, 1.03, 1.0), and gyro bias (-2317, -427, -1220) mdps.
        let sample: [i16; 7] = match MPU_POSE.load(Ordering::Relaxed) {
            1 => [16450, -573, -2458, 340, -38, -7, -20],  // +X
            2 => [-15663, -573, -2458, 340, -38, -7, -20], // -X
            3 => [393, 16302, -2458, 340, -38, -7, -20],   // +Y
            4 => [393, -17449, -2458, 340, -38, -7, -20],  // -Y
            5 => [393, -573, 13926, 340, -38, -7, -20],    // +Z
            6 => [393, -573, -18842, 340, -38, -7, -20],   // -Z
            _ => [8192, -4096, 16384, 340, 164, -82, 41],
        };
        for (registers, value) in self.mpu[0x3b..0x49].chunks_exact_mut(2).zip(sample) {
            registers.copy_from_slice(&value.to_be_bytes());
        }
    }

    fn eeprom_index(offset: u8) -> Option<usize> {
        (offset < 192).then_some(usize::from(offset))
    }

    fn write_eeprom(&mut self, bytes: &[u8]) -> Result<(), HalError> {
        match bytes {
            [] => Ok(()),
            [offset] => {
                self.eeprom_pointer = *offset;
                Ok(())
            }
            [offset, value] => {
                let index = Self::eeprom_index(*offset).ok_or(HalError::BusNack)?;
                self.eeprom_records[index] = *value;
                self.eeprom_pointer = offset.wrapping_add(1);
                Ok(())
            }
            _ => Err(HalError::BusNack),
        }
    }

    fn read_eeprom(&mut self, data: &mut [u8]) {
        for value in data {
            *value = Self::eeprom_index(self.eeprom_pointer)
                .map_or(0xff, |index| self.eeprom_records[index]);
            self.eeprom_pointer = self.eeprom_pointer.wrapping_add(1);
        }
    }
}

#[cfg(feature = "panel")]
impl I2cBus for PanelI2cBus {
    fn write(&mut self, addr7: u8, bytes: &[u8]) -> Result<(), HalError> {
        if addr7 == Self::EEPROM_ADDRESS {
            return self.write_eeprom(bytes);
        }
        if addr7 != Self::MPU_ADDRESS {
            return self.peers.write(addr7, bytes);
        }
        self.check_mpu()?;
        match bytes {
            [] => Ok(()), // address-only probe
            [reg] if usize::from(*reg) < self.mpu.len() => {
                self.mpu_pointer = usize::from(*reg);
                Ok(())
            }
            // The polling driver writes these writable configuration
            // registers. WHO_AM_I and the measurement bytes are read-only.
            [reg @ (0x19..=0x1c | 0x23 | 0x38 | 0x6a..=0x6c), value] => {
                self.mpu[usize::from(*reg)] = *value;
                self.mpu_pointer = usize::from(*reg) + 1;
                Ok(())
            }
            _ => Err(HalError::Unsupported),
        }
    }

    fn read(&mut self, addr7: u8, data: &mut [u8]) -> Result<(), HalError> {
        if addr7 == Self::EEPROM_ADDRESS {
            self.read_eeprom(data);
            return Ok(());
        }
        if addr7 != Self::MPU_ADDRESS {
            return self.peers.read(addr7, data);
        }
        self.check_mpu()?;
        // The fixture supplies a fresh burst only after the polling
        // configuration has enabled all axes, the filter and the PLL.
        // An unnoticed disconnect/reconnect must reinitialize the sensor.
        if self.mpu_pointer == 0x3b
            && data.len() == 14
            && (self.mpu[0x6b] != 0x01
                || self.mpu[0x6c] != 0x00
                || self.mpu[0x19] != 19
                || self.mpu[0x1a] != 0x04
                || self.mpu[0x1b] != 0x18
                || self.mpu[0x1c] != 0x00)
        {
            return Err(HalError::ProtocolError);
        }
        self.refresh_measurements();
        let end = self
            .mpu_pointer
            .checked_add(data.len())
            .ok_or(HalError::InvalidChannel)?;
        let bytes = self
            .mpu
            .get(self.mpu_pointer..end)
            .ok_or(HalError::InvalidChannel)?;
        data.copy_from_slice(bytes);
        self.mpu_pointer = end;
        Ok(())
    }

    fn write_read(&mut self, addr7: u8, write: &[u8], read: &mut [u8]) -> Result<(), HalError> {
        if addr7 != Self::MPU_ADDRESS && addr7 != Self::EEPROM_ADDRESS {
            return self.peers.write_read(addr7, write, read);
        }
        self.write(addr7, write)?;
        self.read(addr7, read)
    }
}

#[cfg(feature = "panel")]
pub struct Keys;

#[cfg(feature = "panel")]
impl gienah_panel::tasks::Keys for Keys {
    fn pressed(&self) -> u8 {
        KEYS.load(Ordering::Relaxed)
    }
}

#[cfg(feature = "panel")]
pub struct Signals;

#[cfg(feature = "panel")]
impl gienah_panel::tasks::Signals for Signals {
    fn write(&mut self, led: bool, buzzer: bool) {
        assert!(!buzzer || led);
    }
}

// Inject virtual input levels or device presence. The actual panel tasks
// handle debounce, filtering and sensor recovery on subsequent RTOS ticks.
#[cfg(feature = "panel")]
pub(super) fn inject_key(args: &str, out: &mut dyn core::fmt::Write) -> bool {
    let Some((name, level)) = args.split_once(' ') else {
        return false;
    };
    if io::inject(name, level, out) {
        return true;
    }
    if name == "light" {
        if level == "off" {
            LIGHT_RAW.store(LIGHT_DISCONNECTED, Ordering::Relaxed);
            let _ = writeln!(out, "Simulated light off");
        } else if let Some(raw) = level.parse::<u16>().ok().filter(|raw| *raw <= 4095) {
            LIGHT_RAW.store(raw, Ordering::Relaxed);
            let _ = writeln!(out, "Simulated light {}", raw);
        } else {
            let _ = writeln!(out, "Usage: board light <0..4095|off>");
        }
        return true;
    }
    if name == "mpu" {
        let link = MPU_LINK.load(Ordering::Relaxed);
        match level {
            "on" => MPU_LINK.store(link | 1, Ordering::Relaxed),
            "off" => MPU_LINK.store(link.wrapping_add(2) & !1, Ordering::Relaxed),
            "x+" => MPU_POSE.store(1, Ordering::Relaxed),
            "x-" => MPU_POSE.store(2, Ordering::Relaxed),
            "y+" => MPU_POSE.store(3, Ordering::Relaxed),
            "y-" => MPU_POSE.store(4, Ordering::Relaxed),
            "z+" => MPU_POSE.store(5, Ordering::Relaxed),
            "z-" => MPU_POSE.store(6, Ordering::Relaxed),
            _ => {
                let _ = writeln!(out, "Usage: board mpu <on|off|x+|x-|y+|y-|z+|z->");
                return true;
            }
        }
        let _ = writeln!(out, "Simulated mpu {}", level);
        return true;
    }
    let mask = match name {
        "key0" => 1,
        "key1" => 2,
        "key2" => 4,
        "wk_up" => 8,
        _ => return false,
    };
    match level {
        "down" => {
            KEYS.fetch_or(mask, Ordering::Relaxed);
        }
        "up" => {
            KEYS.fetch_and(!mask, Ordering::Relaxed);
        }
        _ => return false,
    }
    let _ = writeln!(out, "Simulated {} {}", name, level);
    true
}

// QEMU RAM starts zeroed. The harness may inject a nonzero value here via
// its generic loader, using the symbol address exported from the ELF.
// NOLOAD storage is outside BSS initialization and absent from factory data.
#[cfg(feature = "panel-link")]
#[no_mangle]
#[link_section = ".uninit.gienah_panel_boot_id"]
static mut GIENAH_PANEL_BOOT_ID: u32 = 0;

#[cfg(feature = "panel-link")]
fn link_boot_id() -> u32 {
    // SAFETY: the QEMU loader initializes the optional value before start.
    let id = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(GIENAH_PANEL_BOOT_ID)) };
    if id != 0 {
        id
    } else {
        0x1030_a001
    }
}

pub(super) fn init() -> (Board, Controls) {
    let clock = Stm32Clock::LM3S;
    let console = singleton!(: Stm32Uart1 = Stm32Uart1::init(clock.pclk2_hz, BAUD)).unwrap();
    let gpio = singleton!(: Stm32GpioBank = Stm32GpioBank::with_filter(header_pin)).unwrap();
    let pwm = singleton!(: Stm32Tim2Pwm = Stm32Tim2Pwm::new(Stm32Clock::PLL72.tim2_hz())).unwrap();
    let adc = singleton!(: Stm32Adc1 = Stm32Adc1::new()).unwrap();
    #[cfg(feature = "panel")]
    let i2c = singleton!(: PanelI2cBus = PanelI2cBus::new()).unwrap();
    #[cfg(not(feature = "panel"))]
    let i2c = singleton!(: VirtualI2cBus = VirtualI2cBus::with_24c02()).unwrap();
    device::register_gpio_named("gpio0", "qemu-gpio(PA..PG)", gpio).expect("GPIO");
    device::register_pwm_named("pwm0", "qemu-tim2-pwm(PA1..3)", pwm).expect("PWM");
    device::register_adc_named("adc0", "qemu-adc1-12bit", adc).expect("ADC");
    let i2c_description = if cfg!(feature = "panel") {
        "qemu-i2c(24C02,OLED,MPU6050)"
    } else {
        "qemu-i2c(24C02,OLED)"
    };
    device::register_i2c_named("i2c0", i2c_description, i2c).expect("I2C");
    const NOR_BYTES: usize = if cfg!(all(feature = "panel", feature = "flash-fs")) {
        16384
    } else {
        8192
    };
    let mem = singleton!(: [u8; NOR_BYTES] = [0; NOR_BYTES]).unwrap();
    // Exercise the fitted GD25Q128 in diagnostics/files and the schematic's
    // W25Q128 in core. Only the simulated SPI peer chooses the part.
    let spi = if cfg!(any(
        feature = "demo",
        feature = "flash-fs",
        feature = "panel"
    )) {
        NorSpi::with_jedec(mem, [0xc8, 0x40, 0x18])
    } else {
        NorSpi::new(mem)
    };
    let nor =
        singleton!(: SpiNor128<NorSpi, ChipSelect> = SpiNor128::new(spi, ChipSelect)).unwrap();
    #[cfg(all(feature = "shell", feature = "ext-oled"))]
    gienah_os::qemu_sim::register_qemu_plug_command();
    let board = Board {
        clock,
        source: "LM3S",
        reset: "QEMU",
        console,
        #[cfg(not(feature = "panel"))]
        led0: ActiveLowLed(Pin(true)),
        #[cfg(feature = "panel")]
        pins: panel::Pins {
            #[cfg(feature = "panel-link")]
            link_boot: link_boot_id(),
            #[cfg(feature = "panel-link")]
            link_boot_saved: true,
            #[cfg(feature = "panel-link")]
            link_uart: gienah_stm32f1_hal::PanelUart::init(),
            keys: Keys,
            signals: Signals,
            light: Light,
            peripherals: gienah_panel::peripherals::Ports {
                clock: Rtc,
                inputs: Inputs::new(),
                touch: Touch,
                lights: Lights,
            },
        },
        #[cfg(feature = "tft-display")]
        lcd: Lcd {
            #[cfg(feature = "panel-link")]
            capture: capture::Capture::new(),
        },
        flash: register_flash(nor),
        #[cfg(feature = "watchdog")]
        watchdog: Watchdog,
    };
    let controls = Controls {
        led1: ActiveLowLed(Pin(true)),
        #[cfg(not(feature = "panel"))]
        key0: Pin(false),
        #[cfg(not(feature = "panel"))]
        key_up: Pin(false),
    };
    (board, controls)
}

#[cfg(feature = "watchdog")]
pub struct Watchdog;

#[cfg(feature = "watchdog")]
pub fn enable_watchdog(_: Watchdog) {
    gienah_os::watchdog::enable(|| {
        #[cfg(feature = "bootloader")]
        gienah_bootloader_stm32::service_watchdog();
    });
}
