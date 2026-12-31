//! Board Support Package (BSP) for **Sophgo CV1812H Huashan Pi** (`C906L` AMP `BLCP_2ND`)
//! and QEMU `riscv64` `virt` (`--features qemu`).

use core::cell::UnsafeCell;
#[cfg(feature = "shell")]
use core::fmt::Write;
#[cfg(not(feature = "qemu"))]
use core::mem::MaybeUninit;

#[cfg(any(not(feature = "qemu"), feature = "shell"))]
use gienah_cv1812h_hal::CmdQuPacket;
#[cfg(all(feature = "qemu", feature = "shell"))]
use gienah_cv1812h_hal::MAILBOX_CHANNELS;
#[cfg(not(feature = "qemu"))]
use gienah_cv1812h_hal::{
    Cv1812hClock, Cv1812hGpioBank, Cv1812hGpioPin, Cv1812hMailbox, Cv1812hOpenDrainPin,
    Cv1812hPlic, Cv1812hPwm, Cv1812hSarAdc, DwApbUart, MAILBOX_CHANNELS, MAILBOX_REG_BASE,
    MAILBOX_REG_BUFF, MBOX_INT_C906_2ND, PLIC_BASE, UART1_BASE,
};
#[cfg(feature = "qemu")]
use gienah_cv1812h_hal::{
    Cv1812hClock, Cv1812hGpioBank, Cv1812hMailbox, Cv1812hPwm, Cv1812hSarAdc, DwApbUart,
    QEMU_UART0_BASE,
};
#[cfg(all(feature = "watchdog", not(feature = "qemu")))]
use gienah_cv1812h_hal::{Cv1812hWatchdog, WDT1_BASE};

#[cfg(all(feature = "watchdog", not(feature = "qemu")))]
use gienah_hal::Watchdog;
#[cfg(not(feature = "qemu"))]
use gienah_hal::{ActiveHighLed, BluetoothModule, SoftI2c, WifiModule};
#[cfg(feature = "qemu")]
use gienah_hal::{BluetoothModule, Led, WifiModule};
use gienah_kernel::TaskId;
#[cfg(feature = "ext-oled")]
use gienah_os::drivers::Ssd1306SharedI2c;
#[cfg(feature = "qemu")]
use gienah_os::drivers::{AtBleDriver, AtWifiDriver};
#[cfg(feature = "qemu")]
use gienah_os::qemu_sim::{VirtualAtUart, VirtualI2cBus};
use gienah_os::resource::{reserve_pin, Owner};
use gienah_os::{console, device};

pub const CONSOLE_BAUD: u32 = 115_200;

const BOARD_PIN_I2C_SCL: u8 = 22;
const BOARD_PIN_I2C_SDA: u8 = 23;
const BOARD_PIN_LED: u8 = 45;

#[cfg(any(not(feature = "qemu"), feature = "shell"))]
const IRQ_RX_RING_CAP: usize = 16;

struct SyncStatic<T>(UnsafeCell<T>);
// SAFETY: Single-hart M-mode BSP globals are initialized once in `HuashanPiBoard::init()`
// before `start_scheduler`, then borrowed either uniquely by the device registry / console
// or inside `gienah_kernel::port::with_critical_section` (`mstatus.MIE == 0`).
unsafe impl<T> Sync for SyncStatic<T> {}

#[cfg(not(feature = "qemu"))]
static BOARD_UART: SyncStatic<DwApbUart> =
    SyncStatic(UnsafeCell::new(DwApbUart::new_cv1812h(UART1_BASE)));
#[cfg(feature = "qemu")]
static BOARD_UART: SyncStatic<DwApbUart> =
    SyncStatic(UnsafeCell::new(DwApbUart::new_qemu_16550(QEMU_UART0_BASE)));

static BOARD_GPIO: SyncStatic<Cv1812hGpioBank> =
    SyncStatic(UnsafeCell::new(Cv1812hGpioBank::new()));
static BOARD_PWM: SyncStatic<Cv1812hPwm> =
    SyncStatic(UnsafeCell::new(Cv1812hPwm::new_pwm0().with_pin_map([
        Some(0),
        Some(1),
        Some(2),
        Some(3),
    ])));
static BOARD_ADC: SyncStatic<Cv1812hSarAdc> = SyncStatic(UnsafeCell::new(Cv1812hSarAdc::new()));

#[cfg(not(feature = "qemu"))]
static BOARD_I2C: SyncStatic<MaybeUninit<SoftI2c<Cv1812hOpenDrainPin, Cv1812hOpenDrainPin>>> =
    SyncStatic(UnsafeCell::new(MaybeUninit::uninit()));
#[cfg(feature = "ext-oled")]
static BOARD_OLED: SyncStatic<Ssd1306SharedI2c> =
    SyncStatic(UnsafeCell::new(Ssd1306SharedI2c::new()));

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

#[cfg(not(feature = "qemu"))]
pub type BoardLedType = ActiveHighLed<Cv1812hGpioPin>;
#[cfg(feature = "qemu")]
pub type BoardLedType = QemuVirtualLed;

struct AmpMailboxState {
    mailbox: Cv1812hMailbox,
    #[cfg(any(not(feature = "qemu"), feature = "shell"))]
    last_rx: Option<CmdQuPacket>,
    #[cfg(any(not(feature = "qemu"), feature = "shell"))]
    irq_rx_ring: [CmdQuPacket; IRQ_RX_RING_CAP],
    #[cfg(any(not(feature = "qemu"), feature = "shell"))]
    irq_rx_head: usize,
    #[cfg(any(not(feature = "qemu"), feature = "shell"))]
    irq_rx_len: usize,
    #[cfg(not(feature = "qemu"))]
    irq_events: u32,
}

impl AmpMailboxState {
    #[cfg(not(feature = "qemu"))]
    const fn new() -> Self {
        Self {
            mailbox: Cv1812hMailbox::new_hardware(MAILBOX_REG_BASE, MAILBOX_REG_BUFF),
            last_rx: None,
            irq_rx_ring: [CmdQuPacket::from_raw_u64(0); IRQ_RX_RING_CAP],
            irq_rx_head: 0,
            irq_rx_len: 0,
            irq_events: 0,
        }
    }

    #[cfg(feature = "qemu")]
    const fn new() -> Self {
        #[cfg(feature = "shell")]
        let empty = CmdQuPacket::from_raw_u64(0);
        Self {
            mailbox: Cv1812hMailbox::new_simulated(),
            #[cfg(feature = "shell")]
            last_rx: None,
            #[cfg(feature = "shell")]
            irq_rx_ring: [empty; IRQ_RX_RING_CAP],
            #[cfg(feature = "shell")]
            irq_rx_head: 0,
            #[cfg(feature = "shell")]
            irq_rx_len: 0,
        }
    }

    #[cfg(not(feature = "qemu"))]
    fn record_irq_rx(&mut self, pkt: CmdQuPacket) {
        self.last_rx = Some(pkt);
        self.irq_events = self.irq_events.saturating_add(1);
        if self.irq_rx_len < IRQ_RX_RING_CAP {
            let tail = (self.irq_rx_head + self.irq_rx_len) % IRQ_RX_RING_CAP;
            self.irq_rx_ring[tail] = pkt;
            self.irq_rx_len += 1;
        } else {
            // Overwrite oldest queued ISR packet when ring saturates so newest state is kept.
            self.irq_rx_ring[self.irq_rx_head] = pkt;
            self.irq_rx_head = (self.irq_rx_head + 1) % IRQ_RX_RING_CAP;
        }
    }

    #[cfg(feature = "shell")]
    fn pop_irq_rx(&mut self) -> Option<CmdQuPacket> {
        if self.irq_rx_len == 0 {
            return None;
        }
        let pkt = self.irq_rx_ring[self.irq_rx_head];
        self.irq_rx_head = (self.irq_rx_head + 1) % IRQ_RX_RING_CAP;
        self.irq_rx_len -= 1;
        Some(pkt)
    }
}

static AMP_MAILBOX: SyncStatic<AmpMailboxState> =
    SyncStatic(UnsafeCell::new(AmpMailboxState::new()));

pub struct HuashanPiBoard {
    pub clock: Cv1812hClock,
    pub led: BoardLedType,
    pub console: &'static mut DwApbUart,
}

impl HuashanPiBoard {
    pub fn init() -> Self {
        for (pin, owner) in [
            (9, Owner::CONSOLE),
            (10, Owner::CONSOLE),
            (BOARD_PIN_I2C_SCL, Owner::I2C),
            (BOARD_PIN_I2C_SDA, Owner::I2C),
            (BOARD_PIN_LED, Owner::LED),
        ] {
            reserve_pin(pin, owner).expect("conflicting board pin");
        }

        #[cfg(feature = "qemu")]
        let clock = Cv1812hClock::QEMU_VIRT;
        #[cfg(not(feature = "qemu"))]
        let clock = Cv1812hClock::C906L_700MHZ;

        gienah_kernel::port::riscv64::configure_clint(
            clock.clint_base,
            clock.mtime_hz,
            clock.has_mmio_mtime,
        );

        #[cfg(not(feature = "qemu"))]
        {
            let mut uart = DwApbUart::new_cv1812h(UART1_BASE);
            uart.init(clock.apb_hz, CONSOLE_BAUD);
            // SAFETY: Single-hart boot before `start_scheduler`; `BOARD_UART` is bound once
            // and handed exclusively to `gienah_os::init`.
            let console_ref: &'static mut DwApbUart = unsafe {
                *BOARD_UART.0.get() = uart;
                &mut *BOARD_UART.0.get()
            };

            let led_pin =
                Cv1812hGpioPin::new_output(BOARD_PIN_LED, false).expect("board LED pin 45");
            let led = ActiveHighLed(led_pin);

            // SAFETY: Single-hart pre-scheduler board init; each static peripheral cell is
            // registered once and owned exclusively by `gienah_os::device` thereafter.
            unsafe {
                device::register_gpio_named(
                    "gpio0",
                    "cv1812h-dw-gpio(0..127)",
                    &mut *BOARD_GPIO.0.get(),
                )
                .expect("register gpio0");
                device::register_pwm_named("pwm0", "cv1812h-pwm0(ch0..3)", &mut *BOARD_PWM.0.get())
                    .expect("register pwm0");
                device::register_adc_named(
                    "adc0",
                    "cv1812h-saradc(12bit)",
                    &mut *BOARD_ADC.0.get(),
                )
                .expect("register adc0");

                let sda = Cv1812hOpenDrainPin::new(BOARD_PIN_I2C_SDA).expect("I2C SDA pin 23");
                let scl = Cv1812hOpenDrainPin::new(BOARD_PIN_I2C_SCL).expect("I2C SCL pin 22");
                let i2c_ref = (*BOARD_I2C.0.get()).write(SoftI2c::new(sda, scl, 64));
                device::register_i2c_named("i2c0", "soft-i2c(SDA=23,SCL=22)", i2c_ref)
                    .expect("register i2c0");

                #[cfg(feature = "ext-oled")]
                device::register_display_named("disp0", &mut *BOARD_OLED.0.get())
                    .expect("register disp0");
            }

            gienah_kernel::port::with_critical_section(|| {
                // SAFETY: Interrupts are masked during mailbox hardware initialization.
                unsafe {
                    (*AMP_MAILBOX.0.get()).mailbox.init();
                }
            });

            let hart = current_hart_id();
            let plic = Cv1812hPlic::new(PLIC_BASE);
            plic.init_hart(hart);
            plic.enable(hart, MBOX_INT_C906_2ND, 1);
            gienah_kernel::port::riscv64::set_external_irq_handler(Some(on_plic_external_irq));
            gienah_kernel::port::riscv64::enable_external_interrupts(true);

            gienah_kernel::set_stack_overflow_hook(Some(on_stack_overflow));

            Self {
                clock,
                led,
                console: console_ref,
            }
        }

        #[cfg(feature = "qemu")]
        {
            let mut uart = DwApbUart::new_qemu_16550(QEMU_UART0_BASE);
            uart.init(clock.apb_hz, CONSOLE_BAUD);
            // SAFETY: Single-hart boot before `start_scheduler`; `BOARD_UART` is bound once
            // and handed exclusively to `gienah_os::init`.
            let console_ref: &'static mut DwApbUart = unsafe {
                *BOARD_UART.0.get() = uart;
                &mut *BOARD_UART.0.get()
            };

            // SAFETY: Single-hart pre-scheduler board init; each static peripheral cell is
            // registered once and owned exclusively by `gienah_os::device` thereafter.
            unsafe {
                device::register_gpio_named(
                    "gpio0",
                    "qemu-rv64-gpio(0..127)",
                    &mut *BOARD_GPIO.0.get(),
                )
                .expect("register gpio0");
                device::register_pwm_named(
                    "pwm0",
                    "qemu-rv64-pwm0(ch0..3)",
                    &mut *BOARD_PWM.0.get(),
                )
                .expect("register pwm0");
                device::register_adc_named(
                    "adc0",
                    "qemu-rv64-saradc(12bit)",
                    &mut *BOARD_ADC.0.get(),
                )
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

            gienah_kernel::port::with_critical_section(|| {
                // SAFETY: Single-hart pre-scheduler initialization of simulated AMP mailbox.
                unsafe {
                    (*AMP_MAILBOX.0.get()).mailbox.init();
                }
            });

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

#[cfg(not(feature = "qemu"))]
#[inline]
fn current_hart_id() -> usize {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: Reading `mhartid` in M-mode is pure and side-effect free.
    unsafe {
        let hart: usize;
        core::arch::asm!("csrr {}, mhartid", out(reg) hart, options(nomem, nostack));
        hart
    }
    #[cfg(not(target_arch = "riscv64"))]
    {
        0
    }
}

#[cfg(not(feature = "qemu"))]
fn on_plic_external_irq() {
    let plic = Cv1812hPlic::new(PLIC_BASE);
    let hart = current_hart_id();
    for _ in 0..16 {
        let irq = plic.claim(hart);
        if irq == 0 {
            break;
        }
        if irq == MBOX_INT_C906_2ND {
            let mut batch = [CmdQuPacket::default(); MAILBOX_CHANNELS];
            gienah_kernel::port::with_critical_section(|| {
                // SAFETY: M-mode interrupts are masked inside `_gienah_riscv64_trap_dispatch`
                // and `with_critical_section`, providing exclusive access to `AMP_MAILBOX`.
                let state = unsafe { &mut *AMP_MAILBOX.0.get() };
                let n = state.mailbox.poll_from_linux(&mut batch);
                for pkt in &batch[..n] {
                    state.record_irq_rx(*pkt);
                }
            });
        } else {
            plic.disable(hart, irq);
        }
        plic.complete(hart, irq);
    }
}

fn on_stack_overflow(id: TaskId, name: &'static str) {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: Mask M-mode interrupts before emergency UART diagnostic and halt.
    unsafe {
        core::arch::asm!("csrci mstatus, 0x8", options(nomem, nostack));
    }
    console::write_emergency_fmt(format_args!(
        "\n[CV1812H PANIC] Stack overflow in task '{}' (slot={})\n",
        name,
        id.slot_index()
    ));
    loop {
        #[cfg(target_arch = "riscv64")]
        // SAFETY: `wfi` halts the hart with M-mode interrupts disabled.
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
        #[cfg(not(target_arch = "riscv64"))]
        core::hint::spin_loop();
    }
}

#[cfg(feature = "shell")]
#[inline]
fn split_word(s: &str) -> (&str, &str) {
    let trimmed = s.trim();
    match trimmed.find(' ') {
        Some(idx) => (
            trimmed.get(..idx).unwrap_or(""),
            trimmed.get(idx + 1..).unwrap_or("").trim(),
        ),
        None => (trimmed, ""),
    }
}

#[cfg(feature = "shell")]
#[inline]
fn parse_u32_num(s: &str) -> Option<u32> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u32>().ok()
    }
}

#[cfg(feature = "shell")]
fn parse_mbox_triplet(args: &str) -> Option<(u8, u8, u32)> {
    let (ip_s, rest) = split_word(args);
    let (cmd_s, rest) = split_word(rest);
    let (param_s, extra) = split_word(rest);
    if ip_s.is_empty() || cmd_s.is_empty() || param_s.is_empty() || !extra.is_empty() {
        return None;
    }
    let ip = u8::try_from(parse_u32_num(ip_s)?).ok()?;
    let cmd = u8::try_from(parse_u32_num(cmd_s)?).ok()?;
    let param = parse_u32_num(param_s)?;
    Some((ip, cmd, param))
}

#[cfg(feature = "shell")]
fn cmd_mbox(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_word(args);
    match sub {
        "" | "status" => {
            if !rest.is_empty() {
                let _ = writeln!(
                    out,
                    "Usage: mbox <status | send <ip> <cmd> <param> | poll | sim-linux <ip> <cmd> <param>>"
                );
                return;
            }
            let (simulated, stats, last_rx, queued_irq) =
                gienah_kernel::port::with_critical_section(|| {
                    // SAFETY: `with_critical_section` masks `mstatus.MIE`, preventing concurrent
                    // PLIC ISR access to `AMP_MAILBOX`.
                    let state = unsafe { &*AMP_MAILBOX.0.get() };
                    (
                        state.mailbox.is_simulated(),
                        state.mailbox.stats(),
                        state.last_rx,
                        state.irq_rx_len,
                    )
                });
            let mode = if simulated { "simulated" } else { "hardware" };
            match last_rx {
                None => {
                    let _ = writeln!(
                        out,
                        "AMP mailbox mode={} tx={} rx={} sim_injected={} busy={} irq_queued={} last_rx=none",
                        mode,
                        stats.tx_packets,
                        stats.rx_packets,
                        stats.sim_injected,
                        stats.busy_errors,
                        queued_irq
                    );
                }
                Some(pkt) => {
                    let _ = writeln!(
                        out,
                        "AMP mailbox mode={} tx={} rx={} sim_injected={} busy={} irq_queued={} last_rx=ip={} cmd={} block={} param=0x{:08x} ({})",
                        mode,
                        stats.tx_packets,
                        stats.rx_packets,
                        stats.sim_injected,
                        stats.busy_errors,
                        queued_irq,
                        pkt.ip_id,
                        pkt.cmd_id(),
                        u8::from(pkt.is_blocking()),
                        pkt.param_ptr,
                        pkt.param_ptr
                    );
                }
            }
        }
        "send" => {
            let Some((ip, cmd, param)) = parse_mbox_triplet(rest) else {
                let _ = writeln!(out, "Usage: mbox send <ip> <cmd_0_127> <param>");
                return;
            };
            let Ok(pkt) = CmdQuPacket::new_rtos(ip, cmd, false, param) else {
                let _ = writeln!(out, "[mbox] cmd must be in 0..=127");
                return;
            };
            let res = gienah_kernel::port::with_critical_section(|| {
                // SAFETY: `with_critical_section` serializes task and ISR access to `AMP_MAILBOX`.
                let state = unsafe { &mut *AMP_MAILBOX.0.get() };
                state.mailbox.send_to_linux(pkt)
            });
            match res {
                Ok(ch) => {
                    let _ = writeln!(
                        out,
                        "AMP TX ch={} ip={} cmd={} param=0x{:08x} ({})",
                        ch, ip, cmd, param, param
                    );
                }
                Err(err) => {
                    let _ = writeln!(out, "[mbox] send failed: {:?}", err);
                }
            }
        }
        "poll" => {
            if !rest.is_empty() {
                let _ = writeln!(out, "Usage: mbox poll");
                return;
            }
            let mut drained = [CmdQuPacket::default(); IRQ_RX_RING_CAP + MAILBOX_CHANNELS];
            let count = gienah_kernel::port::with_critical_section(|| {
                // SAFETY: `with_critical_section` serializes task and ISR access to `AMP_MAILBOX`.
                let state = unsafe { &mut *AMP_MAILBOX.0.get() };
                let mut n = 0usize;
                while let Some(pkt) = state.pop_irq_rx() {
                    if n < drained.len() {
                        drained[n] = pkt;
                        n += 1;
                    }
                }
                let direct = state.mailbox.poll_from_linux(&mut drained[n..]);
                for pkt in &drained[n..n + direct] {
                    state.last_rx = Some(*pkt);
                }
                n + direct
            });
            let _ = writeln!(out, "AMP RX count={}", count);
            for (idx, pkt) in drained[..count].iter().enumerate() {
                let _ = writeln!(
                    out,
                    "  [{}] ip={} cmd={} block={} param=0x{:08x} ({})",
                    idx,
                    pkt.ip_id,
                    pkt.cmd_id(),
                    u8::from(pkt.is_blocking()),
                    pkt.param_ptr,
                    pkt.param_ptr
                );
            }
        }
        "sim-linux" => {
            #[cfg(not(feature = "qemu"))]
            {
                let _ = rest;
                let _ = writeln!(out, "sim-linux requires qemu feature");
            }
            #[cfg(feature = "qemu")]
            {
                let Some((ip, cmd, param)) = parse_mbox_triplet(rest) else {
                    let _ = writeln!(out, "Usage: mbox sim-linux <ip> <cmd_0_127> <param>");
                    return;
                };
                let (Ok(linux_pkt), Ok(ack_pkt)) = (
                    CmdQuPacket::new_linux(ip, cmd, false, param),
                    CmdQuPacket::new_rtos(ip, cmd, false, param),
                ) else {
                    let _ = writeln!(out, "[mbox] cmd must be in 0..=127");
                    return;
                };

                let res = gienah_kernel::port::with_critical_section(|| {
                    // SAFETY: `with_critical_section` serializes access to `AMP_MAILBOX`.
                    let state = unsafe { &mut *AMP_MAILBOX.0.get() };
                    state.mailbox.simulate_linux_send(linux_pkt)?;
                    let mut rx_buf = [CmdQuPacket::default(); 1];
                    let got = state.mailbox.poll_from_linux(&mut rx_buf);
                    if got > 0 {
                        state.last_rx = Some(rx_buf[0]);
                    }
                    let ack_ch = state.mailbox.send_to_linux(ack_pkt)?;
                    let _ = state.mailbox.take_simulated_linux_rx(ack_ch);
                    Ok::<u8, gienah_hal::HalError>(ack_ch)
                });

                match res {
                    Ok(ack_ch) => {
                        let _ = writeln!(
                            out,
                            "AMP RX->ACK ch={} ip={} cmd={} param=0x{:08x} ({})",
                            ack_ch, ip, cmd, param, param
                        );
                    }
                    Err(err) => {
                        let _ = writeln!(out, "[mbox] sim-linux failed: {:?}", err);
                    }
                }
            }
        }
        _ => {
            let _ = writeln!(
                out,
                "Usage: mbox <status | send <ip> <cmd> <param> | poll | sim-linux <ip> <cmd> <param>>"
            );
        }
    }
}

#[cfg(feature = "shell")]
pub fn register_mailbox_shell() -> Result<(), gienah_kernel::KernelError> {
    gienah_os::shell::register_command(
        "mbox",
        "CV1812H AMP mailbox (status | send | poll | sim-linux)",
        cmd_mbox,
    )
}

#[cfg(all(feature = "watchdog", not(feature = "qemu")))]
static WATCHDOG: SyncStatic<Cv1812hWatchdog> =
    SyncStatic(UnsafeCell::new(Cv1812hWatchdog::new(WDT1_BASE)));

#[cfg(feature = "watchdog")]
pub fn enable_watchdog() {
    #[cfg(not(feature = "qemu"))]
    {
        // SAFETY: Called once before `start_scheduler`; subsequent feeds run exclusively inside
        // `gienah_os::watchdog`'s critical-section idle callback.
        unsafe {
            (*WATCHDOG.0.get()).start(0x0A);
        }
        gienah_os::watchdog::enable(|| {
            // SAFETY: Invoked by `gienah_os::watchdog` inside `port::with_critical_section`.
            unsafe {
                (*WATCHDOG.0.get()).feed();
            }
        });
    }
    #[cfg(feature = "qemu")]
    {
        gienah_os::watchdog::enable(|| {});
    }
}
