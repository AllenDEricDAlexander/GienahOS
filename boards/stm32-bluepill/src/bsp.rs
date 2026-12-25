//! Board Support Package (BSP) for **STM32F103C8 BluePill** (and QEMU Cortex-M3 `lm3s6965evb` under `--features qemu`).

use core::cell::UnsafeCell;
#[cfg(not(feature = "qemu"))]
use core::mem::MaybeUninit;
use gienah_os::resource::{reserve_pin, Owner};

#[cfg(not(feature = "qemu"))]
use gienah_hal::{ActiveLowLed, BluetoothModule, SoftI2c, WifiModule};
#[cfg(feature = "qemu")]
use gienah_hal::{BluetoothModule, Led, WifiModule};
use gienah_kernel::TaskId;
#[cfg(feature = "ext-oled")]
use gienah_os::drivers::Ssd1306SharedI2c;
#[cfg(feature = "qemu")]
use gienah_os::drivers::{AtBleDriver, AtWifiDriver};
#[cfg(feature = "qemu")]
use gienah_os::qemu_sim::{VirtualAtUart, VirtualI2cBus};
use gienah_os::{console, device};
#[cfg(not(feature = "qemu"))]
use gienah_stm32f1_hal::stm32f1xx_hal::{pac, prelude::*, rcc::Config};
#[cfg(not(feature = "qemu"))]
use gienah_stm32f1_hal::{
    GpioPort, Stm32Adc1, Stm32Clock, Stm32GpioBank, Stm32GpioPin, Stm32OpenDrainPin, Stm32Tim2Pwm,
    Stm32Uart1,
};
#[cfg(feature = "qemu")]
use gienah_stm32f1_hal::{Stm32Clock, Stm32Uart1};

pub const CONSOLE_BAUD: u32 = 115_200;

struct SyncStatic<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncStatic<T> {}

static BOARD_USART1: SyncStatic<Stm32Uart1> = SyncStatic(UnsafeCell::new(Stm32Uart1));
#[cfg(not(feature = "qemu"))]
static BOARD_GPIO: SyncStatic<Stm32GpioBank> = SyncStatic(UnsafeCell::new(Stm32GpioBank::new()));
#[cfg(not(feature = "qemu"))]
static BOARD_PWM: SyncStatic<MaybeUninit<Stm32Tim2Pwm>> =
    SyncStatic(UnsafeCell::new(MaybeUninit::uninit()));
#[cfg(not(feature = "qemu"))]
static BOARD_ADC: SyncStatic<Stm32Adc1> = SyncStatic(UnsafeCell::new(Stm32Adc1::new()));
#[cfg(not(feature = "qemu"))]
static BOARD_I2C: SyncStatic<MaybeUninit<SoftI2c<Stm32OpenDrainPin, Stm32OpenDrainPin>>> =
    SyncStatic(UnsafeCell::new(MaybeUninit::uninit()));
#[cfg(feature = "ext-oled")]
static BOARD_OLED: SyncStatic<Ssd1306SharedI2c> =
    SyncStatic(UnsafeCell::new(Ssd1306SharedI2c::new()));

#[cfg(feature = "qemu")]
pub struct QemuVirtualLed(bool);
#[cfg(feature = "qemu")]
impl Led for QemuVirtualLed {
    fn turn_on(&mut self) {
        self.0 = true;
    }
    fn turn_off(&mut self) {
        self.0 = false;
    }
    fn is_on(&self) -> bool {
        self.0
    }
}

#[cfg(feature = "qemu")]
struct QemuSimIo {
    pins: [bool; 32],
    pwm: [Option<(u32, u16)>; 4],
}

#[cfg(feature = "qemu")]
impl gienah_hal::GpioController for QemuSimIo {
    fn is_pin_valid(&self, pin: u8) -> bool {
        pin < 32
    }
    fn set_pin_mode(
        &mut self,
        pin: u8,
        _mode: gienah_hal::PinMode,
    ) -> Result<(), gienah_hal::HalError> {
        if pin >= 32 {
            return Err(gienah_hal::HalError::InvalidChannel);
        }
        Ok(())
    }
    fn write_pin(&mut self, pin: u8, high: bool) -> Result<(), gienah_hal::HalError> {
        if pin >= 32 {
            return Err(gienah_hal::HalError::InvalidChannel);
        }
        self.pins[pin as usize] = high;
        Ok(())
    }
    fn read_pin(&self, pin: u8) -> Result<bool, gienah_hal::HalError> {
        if pin >= 32 {
            return Err(gienah_hal::HalError::InvalidChannel);
        }
        Ok(self.pins[pin as usize])
    }
    fn toggle_pin(&mut self, pin: u8) -> Result<bool, gienah_hal::HalError> {
        if pin >= 32 {
            return Err(gienah_hal::HalError::InvalidChannel);
        }
        self.pins[pin as usize] = !self.pins[pin as usize];
        Ok(self.pins[pin as usize])
    }
}

#[cfg(feature = "qemu")]
impl gienah_hal::PwmController for QemuSimIo {
    fn max_channel(&self) -> u8 {
        3
    }
    fn set_pwm(&mut self, ch: u8, f: u32, d: u16) -> Result<(), gienah_hal::HalError> {
        if ch > 3 {
            return Err(gienah_hal::HalError::InvalidChannel);
        }
        self.pwm[ch as usize] = Some((f, d));
        Ok(())
    }
    fn disable_pwm(&mut self, ch: u8) -> Result<(), gienah_hal::HalError> {
        if ch > 3 {
            return Err(gienah_hal::HalError::InvalidChannel);
        }
        self.pwm[ch as usize] = None;
        Ok(())
    }
    fn get_pwm(&self, ch: u8) -> Result<Option<(u32, u16)>, gienah_hal::HalError> {
        if ch > 3 {
            return Err(gienah_hal::HalError::InvalidChannel);
        }
        Ok(self.pwm[ch as usize])
    }
}

#[cfg(feature = "qemu")]
impl gienah_hal::AdcController for QemuSimIo {
    fn resolution_bits(&self) -> u8 {
        12
    }
    fn read_raw(&mut self, ch: u8) -> Result<u16, gienah_hal::HalError> {
        if ch > 9 {
            return Err(gienah_hal::HalError::InvalidChannel);
        }
        Ok(2048)
    }
    fn read_millivolts(&mut self, ch: u8) -> Result<u16, gienah_hal::HalError> {
        if ch > 9 {
            return Err(gienah_hal::HalError::InvalidChannel);
        }
        Ok(1650)
    }
}

#[cfg(feature = "qemu")]
static QEMU_GPIO: SyncStatic<QemuSimIo> = SyncStatic(UnsafeCell::new(QemuSimIo {
    pins: [false; 32],
    pwm: [None; 4],
}));
#[cfg(feature = "qemu")]
static QEMU_PWM: SyncStatic<QemuSimIo> = SyncStatic(UnsafeCell::new(QemuSimIo {
    pins: [false; 32],
    pwm: [None; 4],
}));
#[cfg(feature = "qemu")]
static QEMU_ADC: SyncStatic<QemuSimIo> = SyncStatic(UnsafeCell::new(QemuSimIo {
    pins: [false; 32],
    pwm: [None; 4],
}));
#[cfg(feature = "qemu")]
static QEMU_I2C: SyncStatic<VirtualI2cBus> = SyncStatic(UnsafeCell::new(VirtualI2cBus::new()));
#[cfg(feature = "qemu")]
static QEMU_WIFI: SyncStatic<AtWifiDriver<VirtualAtUart>> = SyncStatic(UnsafeCell::new(
    AtWifiDriver::new(VirtualAtUart::new_wifi(), 64),
));
#[cfg(feature = "qemu")]
static QEMU_BLE: SyncStatic<AtBleDriver<VirtualAtUart>> = SyncStatic(UnsafeCell::new(
    AtBleDriver::new(VirtualAtUart::new_ble(), 64),
));

#[cfg(not(feature = "qemu"))]
pub type BoardLedType = ActiveLowLed<Stm32GpioPin>;
#[cfg(feature = "qemu")]
pub type BoardLedType = QemuVirtualLed;

pub struct BluePillBoard {
    pub clock: Stm32Clock,
    pub led: BoardLedType,
    pub console: &'static mut Stm32Uart1,
}

impl BluePillBoard {
    pub fn init() -> Self {
        for (pin, owner) in [
            (9, Owner::CONSOLE),
            (10, Owner::CONSOLE),
            (22, Owner::I2C),
            (23, Owner::I2C),
            (45, Owner::LED),
        ] {
            reserve_pin(pin, owner).expect("conflicting board pin");
        }
        #[cfg(not(feature = "qemu"))]
        {
            let dp = pac::Peripherals::take().unwrap();
            #[cfg(feature = "watchdog")]
            unsafe {
                *WATCHDOG.0.get() = Some(IndependentWatchdog::new(dp.IWDG));
            }
            let mut flash = dp.FLASH.constrain();
            let rcc = dp.RCC.freeze(Config::hsi().sysclk(8.MHz()), &mut flash.acr);

            let clock = Stm32Clock {
                sysclk_hz: rcc.clocks.sysclk().raw(),
                pclk1_hz: rcc.clocks.pclk1().raw(),
                pclk2_hz: rcc.clocks.pclk2().raw(),
            };

            let uart = Stm32Uart1::init(clock.pclk2_hz, CONSOLE_BAUD);
            let console_ref: &'static mut Stm32Uart1 = unsafe {
                *BOARD_USART1.0.get() = uart;
                &mut *BOARD_USART1.0.get()
            };

            let led = ActiveLowLed(Stm32GpioPin::into_push_pull_output(GpioPort::C, 13, true));

            unsafe {
                device::register_gpio_named(
                    "gpio0",
                    "stm32-gpio(PA..PC)",
                    &mut *BOARD_GPIO.0.get(),
                )
                .expect("register gpio0");
                let pwm_ref = (*BOARD_PWM.0.get()).write(Stm32Tim2Pwm::new(clock.pclk1_hz));
                device::register_pwm_named("pwm0", "stm32-tim2-pwm(PA0..3)", pwm_ref)
                    .expect("register pwm0");
                device::register_adc_named("adc0", "stm32-adc1-12bit", &mut *BOARD_ADC.0.get())
                    .expect("register adc0");

                let i2c_ref = (*BOARD_I2C.0.get()).write(SoftI2c::new(
                    Stm32OpenDrainPin::new(GpioPort::B, 7),
                    Stm32OpenDrainPin::new(GpioPort::B, 6),
                    16,
                ));
                device::register_i2c_named("i2c0", "soft-i2c(SDA=PB7,SCL=PB6)", i2c_ref)
                    .expect("register i2c0");

                #[cfg(feature = "ext-oled")]
                device::register_display_named("disp0", &mut *BOARD_OLED.0.get())
                    .expect("register disp0");
            }

            gienah_kernel::set_stack_overflow_hook(Some(on_stack_overflow));

            Self {
                clock,
                led,
                console: console_ref,
            }
        }

        #[cfg(feature = "qemu")]
        {
            // QEMU `lm3s6965evb` runs Cortex-M3 SysTick at 12 MHz main crystal clock
            let clock = Stm32Clock {
                sysclk_hz: 12_000_000,
                pclk1_hz: 12_000_000,
                pclk2_hz: 12_000_000,
            };
            let uart = Stm32Uart1::init(clock.pclk2_hz, CONSOLE_BAUD);
            let console_ref: &'static mut Stm32Uart1 = unsafe {
                *BOARD_USART1.0.get() = uart;
                &mut *BOARD_USART1.0.get()
            };

            unsafe {
                device::register_gpio_named(
                    "gpio0",
                    "qemu-cm3-gpio(0..31)",
                    &mut *QEMU_GPIO.0.get(),
                )
                .expect("register gpio0");
                device::register_pwm_named("pwm0", "qemu-cm3-pwm(0..3)", &mut *QEMU_PWM.0.get())
                    .expect("register pwm0");
                device::register_adc_named("adc0", "qemu-cm3-adc(12bit)", &mut *QEMU_ADC.0.get())
                    .expect("register adc0");
                device::register_i2c_named(
                    "i2c0",
                    "qemu-virtual-i2c(0x3C,0x76)",
                    &mut *QEMU_I2C.0.get(),
                )
                .expect("register i2c0");
                device::register_wifi_named("wifi0", &mut *QEMU_WIFI.0.get())
                    .expect("register wifi0");
                device::register_bluetooth_named("ble0", &mut *QEMU_BLE.0.get())
                    .expect("register ble0");
                #[cfg(feature = "ext-oled")]
                device::register_display_named("disp0", &mut *BOARD_OLED.0.get())
                    .expect("register disp0");
                #[cfg(feature = "shell")]
                gienah_os::qemu_sim::register_qemu_plug_command();
            }

            gienah_kernel::set_stack_overflow_hook(Some(on_stack_overflow));

            Self {
                clock,
                led: QemuVirtualLed(false),
                console: console_ref,
            }
        }
    }

    #[allow(dead_code)]
    pub fn mount_wifi_expansion(&self, module: &'static mut (dyn WifiModule + Send)) {
        device::register_wifi(module);
    }

    #[allow(dead_code)]
    pub fn mount_ble_expansion(&self, module: &'static mut (dyn BluetoothModule + Send)) {
        device::register_bluetooth(module);
    }
}

fn on_stack_overflow(id: TaskId, name: &'static str) {
    console::write_emergency_fmt(format_args!(
        "\n[STM32 PANIC] Stack overflow in task '{}' (slot={})\n",
        name,
        id.slot_index()
    ));
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(all(feature = "watchdog", not(feature = "qemu")))]
use gienah_stm32f1_hal::stm32f1xx_hal::watchdog::IndependentWatchdog;

#[cfg(all(feature = "watchdog", not(feature = "qemu")))]
static WATCHDOG: SyncStatic<Option<IndependentWatchdog>> = SyncStatic(UnsafeCell::new(None));

#[cfg(feature = "watchdog")]
pub fn enable_watchdog() {
    // Board init and the subsequent idle hook are the only accessors.
    #[cfg(not(feature = "qemu"))]
    unsafe {
        (*WATCHDOG.0.get())
            .as_mut()
            .unwrap()
            .start(8000u32.millis());
    }
    gienah_os::watchdog::enable(|| {
        #[cfg(all(feature = "qemu", feature = "bootloader"))]
        gienah_bootloader_stm32::service_watchdog();
        #[cfg(not(feature = "qemu"))]
        unsafe {
            (*WATCHDOG.0.get()).as_mut().unwrap().feed()
        };
    });
}
