//! Board Support Package (BSP) for **ESP8266 NodeMCU / Wemos D1 Mini / ESP-12F**.
//!
//! Mounts onboard IO controllers (`gpio0`, `pwm0`, `adc0`, `i2c0` on D2=GPIO4/D1=GPIO5, optional `spi0`)
//! and optional hot-pluggable expansion drivers (`disp0` SSD1306 OLED, plus hooks for `wifi0` / `ble0`).

use core::cell::UnsafeCell;
use core::fmt::Write;
#[cfg(not(feature = "qemu"))]
use core::mem::MaybeUninit;
use core::panic::PanicInfo;

#[cfg(all(feature = "onboard-hspi", not(feature = "qemu"), not(feature = "ext-at-net")))]
use esp8266_hal::Esp8266Hspi;
#[cfg(not(feature = "qemu"))]
use esp8266_hal::Esp8266OpenDrainPin;
#[cfg(all(feature = "ext-at-net", not(feature = "qemu")))]
use esp8266_hal::Esp8266SoftUart;
use esp8266_hal::{
    ChipInfo, CpuFreq, Esp8266Adc, Esp8266Clock, Esp8266Flash, Esp8266GpioBank, Esp8266Pwm,
    Esp8266SysControl, Esp8266Wdt, GpioPin, Uart0,
};
#[cfg(not(feature = "qemu"))]
use gienah_hal::SoftI2c;
use gienah_hal::{ActiveLowLed, BluetoothModule, ClockInfo, WifiModule};
use gienah_kernel::port::xtensa_lx106::{self, XtensaContextFrame};
use gienah_kernel::TaskId;
#[cfg(any(feature = "ext-at-net", feature = "qemu"))]
use gienah_os::drivers::AtNetStack;
#[cfg(feature = "ext-oled")]
use gienah_os::drivers::Ssd1306SharedI2c;
#[cfg(feature = "qemu")]
use gienah_os::drivers::{AtBleDriver, AtWifiDriver};
#[cfg(feature = "qemu")]
use gienah_os::qemu_sim::{self, iot_sim::VirtualIotAtModem, VirtualAtUart, VirtualI2cBus};
use gienah_os::{console, device, shell};

pub const BOARD_LED_PIN: u8 = 2; // NodeMCU D4 / ESP-12 Blue LED (active-low)
#[cfg(not(feature = "qemu"))]
pub const I2C_SDA_PIN: u8 = 4;   // NodeMCU D2
#[cfg(not(feature = "qemu"))]
pub const I2C_SCL_PIN: u8 = 5;   // NodeMCU D1
#[cfg(all(feature = "ext-at-net", not(feature = "qemu")))]
pub const AT_NET_TX_PIN: u8 = 14; // NodeMCU D5 -> external AT Wi-Fi RX
#[cfg(all(feature = "ext-at-net", not(feature = "qemu")))]
pub const AT_NET_RX_PIN: u8 = 12; // NodeMCU D6 <- external AT Wi-Fi TX
#[cfg(all(feature = "ext-at-net", not(feature = "qemu")))]
pub const AT_NET_BAUD: u32 = 38_400;
pub const CONSOLE_BAUD: u32 = 115_200;

struct SyncStatic<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncStatic<T> {}

static BOARD_UART0: SyncStatic<Uart0> = SyncStatic(UnsafeCell::new(Uart0::new()));
static BOARD_GPIO: SyncStatic<Esp8266GpioBank> = SyncStatic(UnsafeCell::new(Esp8266GpioBank::new()));
static BOARD_PWM: SyncStatic<Esp8266Pwm> = SyncStatic(UnsafeCell::new(Esp8266Pwm::new()));
static BOARD_ADC: SyncStatic<Esp8266Adc> = SyncStatic(UnsafeCell::new(Esp8266Adc::new()));
static BOARD_FLASH: SyncStatic<Esp8266Flash> = SyncStatic(UnsafeCell::new(Esp8266Flash::new()));
static BOARD_SYS: SyncStatic<Esp8266SysControl> =
    SyncStatic(UnsafeCell::new(Esp8266SysControl::new(0x8266_EE, 80)));
#[cfg(not(feature = "qemu"))]
static BOARD_I2C: SyncStatic<MaybeUninit<SoftI2c<Esp8266OpenDrainPin, Esp8266OpenDrainPin>>> =
    SyncStatic(UnsafeCell::new(MaybeUninit::uninit()));
#[cfg(all(feature = "ext-at-net", not(feature = "qemu")))]
static BOARD_AT_NET: SyncStatic<MaybeUninit<AtNetStack<Esp8266SoftUart>>> =
    SyncStatic(UnsafeCell::new(MaybeUninit::uninit()));
#[cfg(feature = "qemu")]
static QEMU_I2C: SyncStatic<VirtualI2cBus> = SyncStatic(UnsafeCell::new(VirtualI2cBus::new()));
#[cfg(feature = "qemu")]
static QEMU_WIFI: SyncStatic<AtWifiDriver<VirtualAtUart>> =
    SyncStatic(UnsafeCell::new(AtWifiDriver::new(VirtualAtUart::new_wifi(), 64)));
#[cfg(feature = "qemu")]
static QEMU_BLE: SyncStatic<AtBleDriver<VirtualAtUart>> =
    SyncStatic(UnsafeCell::new(AtBleDriver::new(VirtualAtUart::new_ble(), 64)));
#[cfg(feature = "qemu")]
static QEMU_AT_NET: SyncStatic<AtNetStack<VirtualIotAtModem>> =
    SyncStatic(UnsafeCell::new(AtNetStack::new(VirtualIotAtModem::new(), 128)));
#[cfg(all(feature = "onboard-hspi", not(feature = "qemu"), not(feature = "ext-at-net")))]
static BOARD_SPI: SyncStatic<MaybeUninit<Esp8266Hspi>> =
    SyncStatic(UnsafeCell::new(MaybeUninit::uninit()));
#[cfg(feature = "ext-oled")]
static BOARD_OLED: SyncStatic<Ssd1306SharedI2c> =
    SyncStatic(UnsafeCell::new(Ssd1306SharedI2c::new()));

pub struct NodeMcuBoard {
    pub clock: Esp8266Clock,
    pub led: ActiveLowLed<GpioPin>,
    pub chip: ChipInfo,
    pub console: &'static mut Uart0,
}

impl NodeMcuBoard {
    pub fn init() -> Self {
        let clock = Esp8266Clock::init(CpuFreq::Mhz80);
        let uart = Uart0::init(clock.bus_hz(), CONSOLE_BAUD);
        let console_ref: &'static mut Uart0 = unsafe {
            *BOARD_UART0.0.get() = uart;
            &mut *BOARD_UART0.0.get()
        };

        let led = ActiveLowLed(GpioPin::into_output(BOARD_LED_PIN, true));
        let chip = ChipInfo::read();

        // Register onboard IO, SPI NOR Flash, and SoC SystemControl into `gienah_os::device`
        unsafe {
            *BOARD_SYS.0.get() =
                Esp8266SysControl::new(chip.chip_id, (clock.cpu_hz() / 1_000_000) as u16);
            device::register_gpio("esp8266-gpio(0..5,12..16)", &mut *BOARD_GPIO.0.get());
            device::register_pwm("esp8266-sigmadelta-pwm", &mut *BOARD_PWM.0.get());
            device::register_adc("esp8266-sar-adc(A0)", &mut *BOARD_ADC.0.get());
            device::register_flash(&mut *BOARD_FLASH.0.get());
            device::register_sys_control(&mut *BOARD_SYS.0.get());

            #[cfg(not(feature = "qemu"))]
            {
                let i2c_ref = (*BOARD_I2C.0.get()).write(SoftI2c::new(
                    Esp8266OpenDrainPin::new(I2C_SDA_PIN),
                    Esp8266OpenDrainPin::new(I2C_SCL_PIN),
                    40,
                ));
                device::register_i2c("soft-i2c(SDA=IO4,SCL=IO5)", i2c_ref);

                #[cfg(feature = "ext-at-net")]
                {
                    let soft_uart =
                        Esp8266SoftUart::new(AT_NET_TX_PIN, AT_NET_RX_PIN, clock.cpu_hz(), AT_NET_BAUD);
                    let net_ref = (*BOARD_AT_NET.0.get()).write(AtNetStack::new(soft_uart, 512));
                    device::register_net(net_ref);
                }
            }

            #[cfg(feature = "qemu")]
            {
                device::register_i2c("qemu-virtual-i2c(0x3C,0x76)", &mut *QEMU_I2C.0.get());
                device::register_wifi(&mut *QEMU_WIFI.0.get());
                device::register_bluetooth(&mut *QEMU_BLE.0.get());
                device::register_net(&mut *QEMU_AT_NET.0.get());
                qemu_sim::register_qemu_plug_command();
                qemu_sim::iot_sim::register_qemu_iot_command();
            }

            #[cfg(all(feature = "onboard-hspi", not(feature = "qemu"), not(feature = "ext-at-net")))]
            {
                let spi_ref = (*BOARD_SPI.0.get()).write(Esp8266Hspi::init(clock.bus_hz(), 4_000_000));
                device::register_spi("esp8266-hspi(IO12..14)", spi_ref);
            }

            // Mount hot-pluggable I2C OLED candidate (`probe_all` marks ONLINE if wired, OFFLINE if absent)
            #[cfg(feature = "ext-oled")]
            device::register_display(&mut *BOARD_OLED.0.get());
        }

        xtensa_lx106::set_fault_handler(on_xtensa_fault);
        gienah_kernel::set_stack_overflow_hook(Some(on_stack_overflow));
        gienah_kernel::set_idle_hook(Some(Esp8266Wdt::feed_static));

        let _ = shell::register_command("chip", "Show ESP8266 OTP ChipID & MAC", cmd_chip);

        Self {
            clock,
            led,
            chip,
            console: console_ref,
        }
    }

    /// Optional helper for hardware variants attaching an external Wi-Fi expansion module.
    #[allow(dead_code)]
    pub fn mount_wifi_expansion(&self, module: &'static mut (dyn WifiModule + Send)) {
        device::register_wifi(module);
    }

    /// Optional helper for hardware variants attaching an external Bluetooth/BLE expansion module.
    #[allow(dead_code)]
    pub fn mount_ble_expansion(&self, module: &'static mut (dyn BluetoothModule + Send)) {
        device::register_bluetooth(module);
    }
}

fn cmd_chip(_args: &str, out: &mut dyn Write) {
    let info = ChipInfo::read();
    let _ = writeln!(
        out,
        "ESP8266EX ChipID: 0x{:06X} | MAC: {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        info.chip_id,
        info.mac[0],
        info.mac[1],
        info.mac[2],
        info.mac[3],
        info.mac[4],
        info.mac[5]
    );
}

fn on_xtensa_fault(frame: &XtensaContextFrame) -> ! {
    console::write_emergency_fmt(format_args!(
        "\n[ESP8266 FAULT] EXCCAUSE={} EPC1=0x{:08X} EXCVADDR=0x{:08X} PS=0x{:08X}\n",
        frame.exccause, frame.pc, frame.excvaddr, frame.ps
    ));
    loop {
        Esp8266Wdt::feed_static();
        core::hint::spin_loop();
    }
}

fn on_stack_overflow(id: TaskId, name: &'static str) {
    console::write_emergency_fmt(format_args!(
        "\n[ESP8266 PANIC] Stack overflow in task '{}' (slot={})\n",
        name,
        id.slot_index()
    ));
    loop {
        Esp8266Wdt::feed_static();
        core::hint::spin_loop();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    let _tok = xtensa_lx106::enter_critical();
    console::write_emergency_fmt(format_args!("\n[ESP8266 PANIC] {}\n", info));
    loop {
        Esp8266Wdt::feed_static();
        core::hint::spin_loop();
    }
}
