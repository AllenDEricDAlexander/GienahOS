//! Interactive Cross-Chip RTOS Serial Shell
//!
//! Built-in kernel, onboard-IO, and hot-pluggable peripheral commands:
//! - Kernel : `help`, `ps`, `free`, `uptime`
//! - Devices: `dev [list|scan|detach <disp|wifi|ble>]`
//! - BoardIO: `gpio <mode|set|tog|get> ...`, `pwm <set|off|get> ...`, `adc [ch]`, `i2c scan`
//! - PlugExt: `disp <clear|text ...>`, `wifi <status|connect|disconnect>`, `ble <status|adv|send>`

use core::cell::UnsafeCell;
use core::fmt::{self, Write};
use core::ptr;

use gienah_hal::{HalError, PinMode, WifiLinkState};
use gienah_kernel::config::MAX_TASKS;
use gienah_kernel::scheduler::task_info_by_slot;
use gienah_kernel::{
    context_switch_count, delay_ms, port, tick_count, KernelError, Priority, TaskId, TaskState,
    SYSTEM_HEAP,
};

use crate::{console, device};

const MAX_CUSTOM_CMDS: usize = 8;
const LINE_BUF_CAP: usize = 80;

pub type ShellCmdFn = fn(args: &str, out: &mut dyn Write);

#[derive(Clone, Copy)]
struct CustomCmd {
    name: &'static str,
    help: &'static str,
    handler: Option<ShellCmdFn>,
}

impl CustomCmd {
    const fn empty() -> Self {
        Self {
            name: "",
            help: "",
            handler: None,
        }
    }
}

struct ShellRegistry {
    cmds: [CustomCmd; MAX_CUSTOM_CMDS],
    len: usize,
}

struct SyncRegistry(UnsafeCell<ShellRegistry>);
unsafe impl Sync for SyncRegistry {}

static REGISTRY: SyncRegistry = SyncRegistry(UnsafeCell::new(ShellRegistry {
    cmds: [CustomCmd::empty(); MAX_CUSTOM_CMDS],
    len: 0,
}));

pub fn register_command(
    name: &'static str,
    help: &'static str,
    handler: ShellCmdFn,
) -> Result<(), KernelError> {
    port::with_critical_section(|| unsafe {
        let reg = &mut *REGISTRY.0.get();
        for i in 0..reg.len {
            if reg.cmds[i].name == name {
                reg.cmds[i].help = help;
                reg.cmds[i].handler = Some(handler);
                return Ok(());
            }
        }
        if reg.len >= MAX_CUSTOM_CMDS {
            return Err(KernelError::NoFreeSlots);
        }
        reg.cmds[reg.len] = CustomCmd {
            name,
            help,
            handler: Some(handler),
        };
        reg.len += 1;
        Ok(())
    })
}

struct ConsoleWriter;

impl fmt::Write for ConsoleWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        console::write_fmt(format_args!("{}", s));
        Ok(())
    }
}

pub fn execute_line(line: &str) {
    let mut out = ConsoleWriter;
    execute_line_to(line, &mut out);
}

pub fn execute_line_to(line: &str, out: &mut dyn Write) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }

    let (cmd, rest) = split_first_word(trimmed);

    match cmd {
        "help" | "?" => cmd_help(out),
        "ps" => cmd_ps(out),
        "free" => cmd_free(out),
        "uptime" => cmd_uptime(out),
        "dev" => cmd_dev(rest, out),
        "gpio" => cmd_gpio(rest, out),
        "pwm" => cmd_pwm(rest, out),
        "adc" => cmd_adc(rest, out),
        "i2c" => cmd_i2c(rest, out),
        "disp" => cmd_disp(rest, out),
        "wifi" => cmd_wifi(rest, out),
        "ble" => cmd_ble(rest, out),
        _ => {
            let custom = port::with_critical_section(|| unsafe {
                let reg = &*REGISTRY.0.get();
                (0..reg.len)
                    .find(|&i| reg.cmds[i].name == cmd)
                    .and_then(|i| reg.cmds[i].handler)
            });
            match custom {
                Some(handler) => handler(rest, out),
                None => {
                    let _ = writeln!(out, "Unknown command '{}'. Type 'help' for commands.", cmd);
                }
            }
        }
    }
}

#[inline]
fn split_first_word(s: &str) -> (&str, &str) {
    let s = s.trim();
    match s.find(' ') {
        Some(idx) => (&s[..idx], s[idx + 1..].trim()),
        None => (s, ""),
    }
}

#[inline]
fn parse_u32(s: &str) -> Option<u32> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u32>().ok()
    }
}

fn report_hal_err(subsys: &str, err: HalError, out: &mut dyn Write) {
    match err {
        HalError::NotAttached => {
            let _ = writeln!(
                out,
                "[{}] not mounted or offline (check wiring & run 'dev scan')",
                subsys
            );
        }
        HalError::InvalidChannel => {
            let _ = writeln!(out, "[{}] invalid or reserved pin/channel", subsys);
        }
        HalError::BusNack => {
            let _ = writeln!(out, "[{}] bus NACK (device disconnected?)", subsys);
        }
        HalError::Timeout => {
            let _ = writeln!(out, "[{}] operation timed out", subsys);
        }
        HalError::Unsupported => {
            let _ = writeln!(out, "[{}] unsupported mode on this pin/chip", subsys);
        }
        HalError::ProtocolError => {
            let _ = writeln!(out, "[{}] protocol error", subsys);
        }
        HalError::Busy => {
            let _ = writeln!(out, "[{}] resource busy or reserved", subsys);
        }
        HalError::StaleHandle => {
            let _ = writeln!(out, "[{}] stale device handle", subsys);
        }
        HalError::NoCapacity => {
            let _ = writeln!(out, "[{}] device/resource table full", subsys);
        }
        HalError::Cancelled => {
            let _ = writeln!(out, "[{}] operation cancelled", subsys);
        }
    }
}

fn cmd_help(out: &mut dyn Write) {
    let _ = writeln!(out, "GienahOS Shell Commands:");
    let _ = writeln!(out, "  help                       - Show available commands");
    let _ = writeln!(out, "  ps                         - List active tasks & stack watermarks");
    let _ = writeln!(out, "  free                       - Show RTOS heap memory usage");
    let _ = writeln!(out, "  uptime                     - Show OS ticks & context switches");
    let _ = writeln!(out, "  dev [list|scan|detach X]   - Inspect / hot-plug scan peripheral slots");
    let _ = writeln!(out, "  gpio <mode|set|tog|get> .. - Control onboard GPIO pins");
    let _ = writeln!(out, "  pwm <set|off|get> ..       - Control PWM (duty 0..1000 permille)");
    let _ = writeln!(out, "  adc [ch]                   - Sample analog raw & mV on ADC channel");
    let _ = writeln!(out, "  i2c scan                   - Probe I2C bus (0x08..0x77) for devices");
    let _ = writeln!(out, "  disp <clear|text row msg>  - Control pluggable display (e.g. SSD1306)");
    let _ = writeln!(out, "  wifi <status|connect|disc> - Control pluggable Wi-Fi module");
    let _ = writeln!(out, "  ble <status|adv|send>      - Control pluggable Bluetooth/BLE module");

    port::with_critical_section(|| unsafe {
        let reg = &*REGISTRY.0.get();
        for i in 0..reg.len {
            let _ = writeln!(out, "  {:<26} - {}", reg.cmds[i].name, reg.cmds[i].help);
        }
    });
}

fn cmd_ps(out: &mut dyn Write) {
    let _ = writeln!(
        out,
        "SLOT  NAME          STATE      PRIO(B/E)  TICKS     STACK(FREE/SIZE)"
    );
    let _ = writeln!(
        out,
        "----  ------------  ---------  ---------  --------  ----------------"
    );
    for slot in 0..MAX_TASKS {
        let Some(info) = task_info_by_slot(slot) else {
            continue;
        };
        let state_str = match info.state {
            TaskState::Running => "Running",
            TaskState::Ready => "Ready",
            TaskState::Blocked { .. } => "Blocked",
            TaskState::Suspended => "Suspend",
            TaskState::Terminated => "Term",
            TaskState::Unused => "Unused",
        };
        let _ = writeln!(
            out,
            "{:<4}  {:<12}  {:<9}  {:>2}/{:<6}  {:<8}  {}/{} B",
            info.id.slot_index(),
            info.name,
            state_str,
            info.base_priority,
            info.effective_priority,
            info.run_ticks,
            info.stack_high_water_mark_bytes,
            info.stack_size
        );
    }
}

fn cmd_free(out: &mut dyn Write) {
    let s = SYSTEM_HEAP.stats();
    let _ = writeln!(
        out,
        "Heap: used={} B, free={} B / {} B (min_ever_free={} B, active_allocs={})",
        s.used_bytes, s.free_bytes, s.total_bytes, s.min_ever_free_bytes, s.active_allocations
    );
}

fn cmd_uptime(out: &mut dyn Write) {
    let ticks = tick_count();
    let sw = context_switch_count();
    let _ = writeln!(
        out,
        "Uptime: {}.{:03} s ({} ticks) | Context switches: {}",
        ticks / 1_000,
        ticks % 1_000,
        ticks,
        sw
    );
}

fn cmd_dev(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_first_word(args);
    match sub {
        "" | "list" => {
            let _ = writeln!(out, "SLOT    CLASS     STATE       DRIVER");
            let _ = writeln!(out, "------  --------  ----------  --------------------");
            for idx in 0..device::DEVICE_SLOT_COUNT {
                if let Some(d) = device::device_by_index(idx) {
                    let _ = writeln!(
                        out,
                        "{:<6}  {:<8}  {:<10}  {}",
                        d.slot_name,
                        d.class.as_str(),
                        d.state.as_str(),
                        d.driver_name
                    );
                }
            }
        }
        "scan" => {
            let (d, w, b) = device::probe_all();
            let _ = writeln!(
                out,
                "Hot-plug scan complete: disp0={}, wifi0={}, ble0={}",
                d.as_str(),
                w.as_str(),
                b.as_str()
            );
        }
        "detach" => match rest {
            "disp" | "disp0" => {
                device::detach_display();
                let _ = writeln!(out, "Detached disp0");
            }
            "wifi" | "wifi0" => {
                device::detach_wifi();
                let _ = writeln!(out, "Detached wifi0");
            }
            "ble" | "ble0" => {
                device::detach_bluetooth();
                let _ = writeln!(out, "Detached ble0");
            }
            _ => {
                let _ = writeln!(out, "Usage: dev detach <disp|wifi|ble>");
            }
        },
        _ => {
            let _ = writeln!(out, "Usage: dev [list | scan | detach <disp|wifi|ble>]");
        }
    }
}

fn cmd_gpio(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_first_word(args);
    let (pin_s, arg2) = split_first_word(rest);
    let Some(pin_u32) = parse_u32(pin_s) else {
        let _ = writeln!(
            out,
            "Usage: gpio mode <pin> <in|up|out|od> | gpio set <pin> <0|1> | gpio tog <pin> | gpio get <pin>"
        );
        return;
    };
    let pin = pin_u32 as u8;

    match sub {
        "mode" => {
            let mode = match arg2 {
                "in" => PinMode::InputFloating,
                "up" => PinMode::InputPullUp,
                "out" => PinMode::OutputPushPull,
                "od" => PinMode::OutputOpenDrain,
                _ => {
                    let _ = writeln!(out, "Mode must be one of: in, up, out, od");
                    return;
                }
            };
            match device::with_gpio(|g| g.set_pin_mode(pin, mode)) {
                Ok(()) => {
                    let _ = writeln!(out, "GPIO {} configured as {:?}", pin, mode);
                }
                Err(e) => report_hal_err("gpio0", e, out),
            }
        }
        "set" => {
            let Some(val) = parse_u32(arg2) else {
                let _ = writeln!(out, "Usage: gpio set <pin> <0|1>");
                return;
            };
            let high = val != 0;
            match device::with_gpio(|g| g.write_pin(pin, high)) {
                Ok(()) => {
                    let _ = writeln!(out, "GPIO {} <= {}", pin, high as u8);
                }
                Err(e) => report_hal_err("gpio0", e, out),
            }
        }
        "tog" | "toggle" => match device::with_gpio(|g| g.toggle_pin(pin)) {
            Ok(level) => {
                let _ = writeln!(out, "GPIO {} toggled => {}", pin, level as u8);
            }
            Err(e) => report_hal_err("gpio0", e, out),
        },
        "get" | "read" => match device::with_gpio(|g| g.read_pin(pin)) {
            Ok(level) => {
                let _ = writeln!(out, "GPIO {} == {}", pin, level as u8);
            }
            Err(e) => report_hal_err("gpio0", e, out),
        },
        _ => {
            let _ = writeln!(
                out,
                "Usage: gpio mode <pin> <in|up|out|od> | gpio set <pin> <0|1> | gpio tog <pin> | gpio get <pin>"
            );
        }
    }
}

fn cmd_pwm(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_first_word(args);
    let (ch_s, tail) = split_first_word(rest);
    let Some(ch_u32) = parse_u32(ch_s) else {
        let _ = writeln!(
            out,
            "Usage: pwm set <ch> <freq_hz> <duty_0_1000> | pwm off <ch> | pwm get <ch>"
        );
        return;
    };
    let ch = ch_u32 as u8;

    match sub {
        "set" => {
            let (f_s, d_s) = split_first_word(tail);
            let (Some(freq), Some(duty)) = (parse_u32(f_s), parse_u32(d_s)) else {
                let _ = writeln!(out, "Usage: pwm set <ch> <freq_hz> <duty_0_1000>");
                return;
            };
            let duty_pm = (duty.min(1_000)) as u16;
            match device::with_pwm(|p| p.set_pwm(ch, freq, duty_pm)) {
                Ok(()) => {
                    let _ = writeln!(
                        out,
                        "PWM ch{} <= {} Hz, {}.{}% duty",
                        ch,
                        freq,
                        duty_pm / 10,
                        duty_pm % 10
                    );
                }
                Err(e) => report_hal_err("pwm0", e, out),
            }
        }
        "off" => match device::with_pwm(|p| p.disable_pwm(ch)) {
            Ok(()) => {
                let _ = writeln!(out, "PWM ch{} disabled", ch);
            }
            Err(e) => report_hal_err("pwm0", e, out),
        },
        "get" => match device::with_pwm(|p| p.get_pwm(ch)) {
            Ok(Some((freq, duty))) => {
                let _ = writeln!(
                    out,
                    "PWM ch{}: ACTIVE @ {} Hz, {}.{}% ({}/1000)",
                    ch,
                    freq,
                    duty / 10,
                    duty % 10,
                    duty
                );
            }
            Ok(None) => {
                let _ = writeln!(out, "PWM ch{}: OFF", ch);
            }
            Err(e) => report_hal_err("pwm0", e, out),
        },
        _ => {
            let _ = writeln!(
                out,
                "Usage: pwm set <ch> <freq_hz> <duty_0_1000> | pwm off <ch> | pwm get <ch>"
            );
        }
    }
}

fn cmd_adc(args: &str, out: &mut dyn Write) {
    let (w, _) = split_first_word(args);
    let ch = if w.is_empty() {
        0u8
    } else {
        match parse_u32(w) {
            Some(v) => v as u8,
            None => {
                let _ = writeln!(out, "Usage: adc [channel]");
                return;
            }
        }
    };

    match device::with_adc(|a| {
        let bits = a.resolution_bits();
        let raw = a.read_raw(ch)?;
        let mv = a.read_millivolts(ch)?;
        Ok((bits, raw, mv))
    }) {
        Ok((bits, raw, mv)) => {
            let _ = writeln!(out, "ADC ch{} ({}-bit): raw={} | {} mV", ch, bits, raw, mv);
        }
        Err(e) => report_hal_err("adc0", e, out),
    }
}

fn cmd_i2c(args: &str, out: &mut dyn Write) {
    let (sub, _) = split_first_word(args);
    if sub != "scan" && !sub.is_empty() {
        let _ = writeln!(out, "Usage: i2c scan");
        return;
    }

    let mut found = [0u8; 32];
    let mut n = 0usize;
    let res = device::with_i2c(|bus| {
        for addr in 0x08u8..=0x77u8 {
            if bus.probe_address(addr) && n < found.len() {
                found[n] = addr;
                n += 1;
            }
        }
        Ok(())
    });

    match res {
        Ok(()) => {
            if n == 0 {
                let _ = writeln!(out, "I2C scan (0x08..0x77): no devices responded");
            } else {
                let _ = write!(out, "I2C scan found {} device(s):", n);
                for &a in &found[..n] {
                    let _ = write!(out, " 0x{:02X}", a);
                }
                let _ = writeln!(out);
            }
        }
        Err(e) => report_hal_err("i2c0", e, out),
    }
}

fn cmd_disp(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_first_word(args);
    match sub {
        "clear" => match device::with_display(|d| d.clear()) {
            Ok(()) => {
                let _ = writeln!(out, "Display cleared");
            }
            Err(e) => report_hal_err("disp0", e, out),
        },
        "text" => {
            let (row_s, msg) = split_first_word(rest);
            let Some(row) = parse_u32(row_s) else {
                let _ = writeln!(out, "Usage: disp text <row_0_7> <message>");
                return;
            };
            match device::with_display(|d| d.write_text(0, row as u8, msg)) {
                Ok(()) => {
                    let _ = writeln!(out, "Display row {} <= \"{}\"", row, msg);
                }
                Err(e) => report_hal_err("disp0", e, out),
            }
        }
        _ => {
            let _ = writeln!(out, "Usage: disp clear | disp text <row_0_7> <message>");
        }
    }
}

fn cmd_wifi(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_first_word(args);
    match sub {
        "" | "status" => match device::with_wifi(|w| Ok((w.driver_name(), w.link_state()))) {
            Ok((drv, WifiLinkState::Disconnected)) => {
                let _ = writeln!(out, "Wi-Fi ({}): DISCONNECTED", drv);
            }
            Ok((drv, WifiLinkState::Connected { ip })) => {
                let _ = writeln!(
                    out,
                    "Wi-Fi ({}): CONNECTED IP={}.{}.{}.{}",
                    drv, ip[0], ip[1], ip[2], ip[3]
                );
            }
            Err(e) => report_hal_err("wifi0", e, out),
        },
        "connect" => {
            let (ssid, pwd) = split_first_word(rest);
            if ssid.is_empty() {
                let _ = writeln!(out, "Usage: wifi connect <ssid> <password>");
                return;
            }
            match device::with_wifi(|w| w.connect_ap(ssid, pwd)) {
                Ok(ip) => {
                    let _ = writeln!(
                        out,
                        "Wi-Fi connected to '{}', IP={}.{}.{}.{}",
                        ssid, ip[0], ip[1], ip[2], ip[3]
                    );
                }
                Err(e) => report_hal_err("wifi0", e, out),
            }
        }
        "disc" | "disconnect" => match device::with_wifi(|w| w.disconnect_ap()) {
            Ok(()) => {
                let _ = writeln!(out, "Wi-Fi disconnected");
            }
            Err(e) => report_hal_err("wifi0", e, out),
        },
        _ => {
            let _ = writeln!(out, "Usage: wifi [status | connect <ssid> <pass> | disconnect]");
        }
    }
}

fn cmd_ble(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_first_word(args);
    match sub {
        "" | "status" => match device::with_bluetooth(|b| Ok((b.driver_name(), b.state()))) {
            Ok((drv, st)) => {
                let _ = writeln!(out, "Bluetooth ({}): {:?}", drv, st);
            }
            Err(e) => report_hal_err("ble0", e, out),
        },
        "adv" => {
            let name = if rest.is_empty() { "GienahOS" } else { rest };
            match device::with_bluetooth(|b| b.set_advertising(name, true)) {
                Ok(()) => {
                    let _ = writeln!(out, "BLE advertising started as '{}'", name);
                }
                Err(e) => report_hal_err("ble0", e, out),
            }
        }
        "send" => match device::with_bluetooth(|b| b.send_data(rest.as_bytes())) {
            Ok(n) => {
                let _ = writeln!(out, "BLE sent {} bytes", n);
            }
            Err(e) => report_hal_err("ble0", e, out),
        },
        _ => {
            let _ = writeln!(out, "Usage: ble [status | adv <name> | send <text>]");
        }
    }
}

fn shell_task_main(_arg: *mut ()) {
    let mut buf = [0u8; LINE_BUF_CAP];
    let mut len = 0usize;

    console::write_fmt(format_args!("\ngienah> "));
    loop {
        let mut got_any = false;
        while let Some(b) = console::try_read_byte() {
            got_any = true;
            match b {
                b'\r' | b'\n' => {
                    console::write_fmt(format_args!("\n"));
                    if let Ok(line) = core::str::from_utf8(&buf[..len]) {
                        execute_line(line);
                    }
                    len = 0;
                    console::write_fmt(format_args!("gienah> "));
                }
                0x08 | 0x7F => {
                    if len > 0 {
                        len -= 1;
                        console::write_byte(0x08);
                        console::write_byte(b' ');
                        console::write_byte(0x08);
                    }
                }
                0x20..=0x7E => {
                    if len < LINE_BUF_CAP {
                        buf[len] = b;
                        len += 1;
                        console::write_byte(b);
                    }
                }
                _ => {}
            }
        }

        if !got_any {
            delay_ms(25);
        }
    }
}

struct NbShellState {
    buf: [u8; LINE_BUF_CAP],
    len: usize,
}

struct SyncNbShell(UnsafeCell<NbShellState>);
unsafe impl Sync for SyncNbShell {}

static NB_SHELL: SyncNbShell = SyncNbShell(UnsafeCell::new(NbShellState {
    buf: [0; LINE_BUF_CAP],
    len: 0,
}));

/// Print initial `gienah> ` prompt for non-blocking event-driven / SDK-hosted boards.
pub fn start_nonblocking_shell() {
    unsafe {
        (*NB_SHELL.0.get()).len = 0;
    }
    console::write_fmt(format_args!("\ngienah> "));
}

/// Drain any available UART bytes and execute completed commands without blocking.
pub fn poll_nonblocking_shell() {
    unsafe {
        let st = &mut *NB_SHELL.0.get();
        while let Some(b) = console::try_read_byte() {
            match b {
                b'\r' | b'\n' => {
                    console::write_fmt(format_args!("\n"));
                    if let Ok(line) = core::str::from_utf8(&st.buf[..st.len]) {
                        execute_line(line);
                    }
                    st.len = 0;
                    console::write_fmt(format_args!("gienah> "));
                }
                0x08 | 0x7F => {
                    if st.len > 0 {
                        st.len -= 1;
                        console::write_byte(0x08);
                        console::write_byte(b' ');
                        console::write_byte(0x08);
                    }
                }
                0x20..=0x7E => {
                    if st.len < LINE_BUF_CAP {
                        st.buf[st.len] = b;
                        st.len += 1;
                        console::write_byte(b);
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(feature = "alloc")]
pub fn spawn_shell_task(priority: Priority, stack_bytes: usize) -> Result<TaskId, KernelError> {
    gienah_kernel::spawn("os_shell", priority, stack_bytes, shell_task_main, ptr::null_mut())
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    port::with_critical_section(|| unsafe {
        (*REGISTRY.0.get()).len = 0;
    });
}
