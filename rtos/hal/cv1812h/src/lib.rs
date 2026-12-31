//! # `gienah-cv1812h-hal` — Sophgo CV1812H (`C906L` AMP) SoC HAL & `rtos_cmdqu` Mailbox
//!
//! Zero-dependency Hardware Abstraction Layer implementing [`gienah_hal`] traits for the
//! XuanTie `C906L` (`C906_2ND`) RTOS core on Sophgo CV1812H (Huashan Pi) and QEMU `riscv64` `virt`:
//! - [`memmap`]: CV1812H & QEMU `virt` physical memory map constants
//! - [`uart::DwApbUart`]: DesignWare `DW_apb_uart` (`reg_shift = 2`) & QEMU 16550 (`reg_shift = 0`)
//! - [`gpio`]: 128-pin `DW_apb_gpio` (`GPIO0..GPIO3`) controller & pin handles with shadow simulation
//! - [`peripherals`]: [`Cv1812hClock`], [`Cv1812hWatchdog`], [`Cv1812hPwm`], [`Cv1812hSarAdc`], [`Cv1812hPlic`]
//! - [`mailbox`]: Wire-compatible 8-byte [`CmdQuPacket`] (`cmdqu_t`) & 8-channel [`Cv1812hMailbox`]

#![cfg_attr(not(test), no_std)]

pub use gienah_hal;

pub mod gpio;
pub mod mailbox;
pub mod memmap;
pub mod peripherals;
pub mod uart;

pub use gpio::{
    Cv1812hGpioBank, Cv1812hGpioPin, Cv1812hOpenDrainPin, GPIO_BANKS, GPIO_PINS_PER_BANK,
    MAX_GPIO_PINS,
};
pub use mailbox::{
    CmdQuPacket, Cv1812hMailbox, MailboxStats, CPU_LINUX, CPU_RTOS, MAILBOX_CHANNELS,
};
pub use memmap::*;
pub use peripherals::{
    Cv1812hClock, Cv1812hPlic, Cv1812hPwm, Cv1812hSarAdc, Cv1812hWatchdog, PWM_CHANNELS,
    SARADC_CHANNELS,
};
pub use uart::DwApbUart;

#[cfg(test)]
mod tests {
    use super::*;
    use gienah_hal::{
        ActiveHighLed, ActiveLowLed, AdcController, ClockInfo, GpioController, HalError, I2cBus,
        InputPin, Led, OpenDrainPin, OutputPin, PinMode, PwmController, SerialRead, SerialWrite,
        SoftI2c, StatefulOutputPin, Watchdog,
    };

    #[test]
    fn memmap_and_clock_profiles_match_cv1812h_contract() {
        assert_eq!(DRAM_BASE, 0x8000_0000);
        assert_eq!(DRAM_BYTES_256M, 256 * 1024 * 1024);
        assert_eq!(BLCP_2ND_RUNADDR, 0x8FE0_0000);
        assert_eq!(BLCP_2ND_BYTES, 2 * 1024 * 1024);
        assert_eq!(UART0_BASE, 0x0414_0000);
        assert_eq!(UART1_BASE, 0x0415_0000);
        assert_eq!(UART2_BASE, 0x0416_0000);
        assert_eq!(UART3_BASE, 0x0417_0000);
        assert_eq!(UART4_BASE, 0x041C_0000);
        assert_eq!(WDT0_BASE, 0x0301_0000);
        assert_eq!(WDT1_BASE, 0x0301_1000);
        assert_eq!(GPIO0_BASE, 0x0302_0000);
        assert_eq!(PWM0_BASE, 0x0306_0000);
        assert_eq!(SARADC_BASE, 0x030F_0000);
        assert_eq!(PLIC_BASE, 0x7000_0000);
        assert_eq!(CLINT_BASE, 0x7400_0000);
        assert_eq!(MAILBOX_REG_BASE, 0x0190_0000);
        assert_eq!(MAILBOX_REG_BUFF, 0x0190_0400);
        assert_eq!(MBOX_INT_C906_2ND, 61);
        assert_eq!(QEMU_UART0_BASE, 0x1000_0000);
        assert_eq!(QEMU_CLINT_BASE, 0x0200_0000);
        assert_eq!(QEMU_PLIC_BASE, 0x0C00_0000);

        let hw_clk = Cv1812hClock::C906L_700MHZ;
        assert_eq!(hw_clk.cpu_hz(), 700_000_000);
        assert_eq!(hw_clk.bus_hz(), 25_000_000);
        assert_eq!(hw_clk.mtime_hz, 25_000_000);
        assert!(!hw_clk.has_mmio_mtime);

        let qemu_clk = Cv1812hClock::QEMU_VIRT;
        assert_eq!(qemu_clk.cpu_hz(), 10_000_000);
        assert_eq!(qemu_clk.bus_hz(), 10_000_000);
        assert!(qemu_clk.has_mmio_mtime);
    }

    #[test]
    fn uart_dw_apb_and_qemu_16550_modes_work_on_mock_buffers() {
        // 25 MHz / (16 * 115200) = 13.56 -> rounded divisor 14
        assert_eq!(DwApbUart::baud_divisor(25_000_000, 115_200), 14);

        let mut dw_regs = [0u32; 32];
        dw_regs[5] = 0x61; // LSR: TEMT | THRE | DR
        dw_regs[0] = b'G' as u32;
        let mut dw = DwApbUart::new_cv1812h(dw_regs.as_mut_ptr() as usize);
        assert_eq!(dw.reg_shift(), 2);
        assert_eq!(dw.try_read_byte(), Some(b'G'));
        dw.init(25_000_000, 115_200);
        assert_eq!(dw_regs[3] & 0xFF, 0x03); // 8N1, DLAB cleared
        assert_eq!(dw_regs[2] & 0xFF, 0x07); // FCR = 0x07
        dw_regs[5] = 0x60;
        dw.write_byte(b'!');
        dw.flush();
        assert_eq!(dw_regs[0] & 0xFF, b'!' as u32);

        let mut ns_regs = [0u8; 8];
        ns_regs[5] = 0x60;
        let mut ns = DwApbUart::new_qemu_16550(ns_regs.as_mut_ptr() as usize);
        assert_eq!(ns.reg_shift(), 0);
        ns.init(10_000_000, 115_200);
        ns_regs[5] = 0x60;
        assert_eq!(ns.try_read_byte(), None);
        ns.write_byte(b'Q');
        assert_eq!(ns_regs[0], b'Q');
    }

    #[test]
    fn gpio_bank_pin_led_and_open_drain_shadow_operations() {
        let mut bank = Cv1812hGpioBank::new();
        assert!(bank.is_pin_valid(0));
        assert!(bank.is_pin_valid(127));
        assert!(!bank.is_pin_valid(128));
        assert_eq!(
            bank.set_pin_mode(128, PinMode::OutputPushPull),
            Err(HalError::InvalidChannel)
        );

        let pin = Cv1812hGpioBank::encode_pin(2, 5).expect("bank2 pin5");
        assert_eq!(pin, 69);
        bank.set_pin_mode(pin, PinMode::OutputPushPull)
            .expect("mode out");
        assert_eq!(bank.read_pin(pin), Ok(false));
        bank.write_pin(pin, true).expect("write high");
        assert_eq!(bank.read_pin(pin), Ok(true));
        assert_eq!(bank.toggle_pin(pin), Ok(false));
        assert_eq!(bank.read_pin(pin), Ok(false));

        // Pull-up input + simulated external low
        bank.set_pin_mode(12, PinMode::InputPullUp)
            .expect("mode pullup");
        assert_eq!(bank.read_pin(12), Ok(true));
        bank.set_simulated_input(12, false).expect("sim low");
        assert_eq!(bank.read_pin(12), Ok(false));

        // Direct OutputPin / StatefulOutputPin + ActiveHighLed & ActiveLowLed with Cv1812hGpioPin
        let mut gp_hi = Cv1812hGpioPin::new_output(15, false).expect("gp15");
        assert!(!gp_hi.is_set_high());
        gp_hi.set_high();
        assert!(gp_hi.is_set_high());
        gp_hi.set_low();
        assert!(gp_hi.is_set_low());
        let mut led_hi = ActiveHighLed(gp_hi);
        assert!(!led_hi.is_on());
        led_hi.turn_on();
        assert!(led_hi.is_on());
        assert!(!led_hi.toggle());

        let gp_lo = Cv1812hGpioPin::new_output(16, true).expect("gp16");
        let mut led_lo = ActiveLowLed(gp_lo);
        assert!(!led_lo.is_on());
        led_lo.turn_on();
        assert!(led_lo.is_on());
        assert!(led_lo.0.is_low());

        let mut gp_in = Cv1812hGpioPin::new_input(17).expect("gp17");
        gp_in.set_simulated_level(true);
        assert!(gp_in.is_high());

        // OpenDrainPin with SoftI2c (no target attached -> released SDA high -> BusNack)
        let mut sda = Cv1812hOpenDrainPin::new(20).expect("sda");
        let scl = Cv1812hOpenDrainPin::new(21).expect("scl");
        assert!(sda.is_line_high());
        sda.drive_low();
        assert!(!sda.is_line_high());
        sda.release_high();
        assert!(sda.is_line_high());

        let mut i2c = SoftI2c::new(sda, scl, 4);
        assert_eq!(i2c.probe_address_result(0x3C), Ok(false));
    }

    #[test]
    fn pwm_adc_watchdog_and_plic_operations() {
        let mut pwm = Cv1812hPwm::new_pwm0();
        assert_eq!(pwm.max_channel(), 3);
        assert_eq!(pwm.get_pwm(0), Ok(None));
        assert_eq!(pwm.set_pwm(4, 1_000, 500), Err(HalError::InvalidChannel));
        assert_eq!(pwm.set_pwm(0, 0, 500), Err(HalError::InvalidChannel));
        assert_eq!(pwm.set_pwm(0, 1_000, 1_001), Err(HalError::InvalidChannel));

        pwm.set_pwm(2, 25_000, 250).expect("pwm ch2");
        assert_eq!(pwm.get_pwm(2), Ok(Some((25_000, 250))));
        assert_eq!(pwm.compute_periods(25_000, 250), (4_000, 1_000));
        pwm.disable_pwm(2).expect("disable ch2");
        assert_eq!(pwm.get_pwm(2), Ok(None));

        let mut adc = Cv1812hSarAdc::new();
        assert_eq!(adc.resolution_bits(), 12);
        assert_eq!(adc.read_sample(4), Err(HalError::InvalidChannel));
        adc.set_simulated_raw(1, 2048).expect("sim ch1");
        let (raw, mv) = adc.read_sample(1).expect("sample ch1");
        assert_eq!(raw, 2048);
        assert_eq!(mv, 1650);
        assert_eq!(adc.read_millivolts(3), Ok(3300));

        let mut wdt = Cv1812hWatchdog::new_wdt1();
        assert!(!wdt.is_enabled());
        wdt.start(10);
        assert!(wdt.is_enabled());
        wdt.feed();
        wdt.feed();
        assert_eq!(wdt.feed_count(), 2);

        let plic = Cv1812hPlic::new_cv1812h();
        assert_eq!(plic.base(), PLIC_BASE);
        plic.init_hart(0);
        plic.enable(0, MBOX_INT_C906_2ND, 1);
        assert_eq!(plic.claim(0), 0);
        plic.complete(0, MBOX_INT_C906_2ND);
        plic.disable(0, MBOX_INT_C906_2ND);
    }
}
