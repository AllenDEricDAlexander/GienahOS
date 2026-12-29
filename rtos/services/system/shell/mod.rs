//! Interactive Cross-Chip RTOS Serial Shell
//!
//! Built-in kernel, onboard-IO, and hot-pluggable peripheral commands:
//! - Kernel : `help`, `ps`, `free`, `uptime`
//! - Devices: `dev [list|scan|detach <disp|wifi|ble>]`
//! - BoardIO: `gpio <mode|set|tog|get> ...`, `pwm <set|off|get> ...`, `adc [ch]`, `i2c scan`
//! - PlugExt: `disp <clear|text ...>`, `wifi <status|connect|disconnect>`, `ble <status|adv|send>`

use core::cell::UnsafeCell;
use core::fmt::{self, Write};
#[cfg(feature = "alloc")]
use core::ptr;
#[cfg(feature = "fs")]
pub mod files;

use gienah_hal::{DeviceClass, HalError, PinMode, WifiLinkState};
use gienah_kernel::config::MAX_TASKS;
use gienah_kernel::scheduler::task_info_by_slot;
use gienah_kernel::{context_switch_count, port, tick_count, KernelError, TaskState, SYSTEM_HEAP};

#[cfg(feature = "alloc")]
use gienah_kernel::{delay_ms, Priority, TaskId};
#[cfg(feature = "alloc")]
use gienah_os_core::watchdog;
use gienah_os_core::{console, device};

const MAX_CUSTOM_CMDS: usize = 12;
// Accept one full file record or a 32-byte SSID and a 64-byte PSK.
const LINE_BUF_CAP: usize = 128;

pub type ShellCmdFn = fn(args: &str, out: &mut dyn Write);

/// Decide whether the next character of a command's arguments is secret.
/// The prefix excludes the command name and its first separating space.
/// Further spaces, including a trailing space, are preserved.
pub type ShellSecretFn = fn(args_prefix: &[u8]) -> bool;

#[derive(Clone, Copy)]
struct CustomCmd {
    name: &'static str,
    help: &'static str,
    handler: Option<ShellCmdFn>,
    secret: Option<ShellSecretFn>,
}

impl CustomCmd {
    const fn empty() -> Self {
        Self {
            name: "",
            help: "",
            handler: None,
            secret: None,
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
    register_command_inner(name, help, handler, None)
}

/// Register an extension with its own echo policy. The policy is called
/// outside the registry's critical section whenever arguments are typed.
/// Keep it bounded and side-effect-free.
pub fn register_command_with_secret(
    name: &'static str,
    help: &'static str,
    handler: ShellCmdFn,
    secret: ShellSecretFn,
) -> Result<(), KernelError> {
    register_command_inner(name, help, handler, Some(secret))
}

fn register_command_inner(
    name: &'static str,
    help: &'static str,
    handler: ShellCmdFn,
    secret: Option<ShellSecretFn>,
) -> Result<(), KernelError> {
    let entry = CustomCmd {
        name,
        help,
        handler: Some(handler),
        secret,
    };
    port::with_critical_section(|| unsafe {
        let reg = &mut *REGISTRY.0.get();
        for i in 0..reg.len {
            if reg.cmds[i].name == name {
                reg.cmds[i] = entry;
                return Ok(());
            }
        }
        if reg.len >= MAX_CUSTOM_CMDS {
            return Err(KernelError::NoFreeSlots);
        }
        reg.cmds[reg.len] = entry;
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

    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> fmt::Result {
        // Keep one UART lease for the whole write! / writeln! call. The
        // default implementation releases it between each formatted field,
        // allowing periodic telemetry to split a reading in two.
        console::write_fmt(args);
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

    match resolve_command(cmd) {
        Some(handler) => handler(rest, out),
        None => {
            let _ = writeln!(out, "Unknown command '{}'. Type 'help' for commands.", cmd);
        }
    }
}

// Give built-ins the same call boundary as registered commands. Inlining
// every handler into the RX loop exhausts LX106 register spill slots with LTO.
fn resolve_command(cmd: &str) -> Option<ShellCmdFn> {
    match cmd {
        "help" | "?" => Some(cmd_help),
        "ps" => Some(cmd_ps),
        "free" => Some(cmd_free),
        "uptime" => Some(cmd_uptime),
        "dev" => Some(cmd_dev),
        "gpio" => Some(cmd_gpio),
        "pwm" => Some(cmd_pwm),
        "adc" => Some(cmd_adc),
        "i2c" => Some(cmd_i2c),
        "disp" => Some(cmd_disp),
        "wifi" => Some(cmd_wifi),
        "ble" => Some(cmd_ble),
        _ => port::with_critical_section(|| unsafe {
            let reg = &*REGISTRY.0.get();
            reg.cmds[..reg.len]
                .iter()
                .find(|entry| entry.name == cmd)
                .and_then(|entry| entry.handler)
        }),
    }
}

#[inline]
fn split_first_word(s: &str) -> (&str, &str) {
    let s = s.trim();
    match s.find(' ') {
        Some(idx) => (
            s.get(..idx).unwrap_or(""),
            s.get(idx + 1..).unwrap_or("").trim(),
        ),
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

// LX106 cannot load bytes directly from mapped instruction Flash. Keep
// static help and usage lines there and copy only the line being printed.
// Write each complete line in one call so telemetry cannot split it.
#[cfg(any(target_arch = "xtensa", test))]
const LINE_BYTES: usize = 96;

#[cfg(any(target_arch = "xtensa", test))]
fn write_flash_line(out: &mut dyn Write, words: &'static [u32], byte_len: usize) {
    let asset = gienah_os_core::memory::flash::FlashAsset { words, byte_len };
    let mut buf = [0; LINE_BYTES];
    let len = asset.read_chunk(0, &mut buf);
    if let Ok(line) = core::str::from_utf8(&buf[..len]) {
        let _ = out.write_str(line);
    }
}

macro_rules! static_line {
    ($out:expr, $line:literal $(,)?) => {{
        #[cfg(any(target_arch = "xtensa", test))]
        {
            const BYTES: &[u8] = concat!($line, "\n").as_bytes();
            const _: () = assert!(BYTES.len() <= LINE_BYTES);
            #[cfg_attr(target_arch = "xtensa", link_section = ".irom0.text")]
            static WORDS: [u32; BYTES.len().div_ceil(4)] =
                gienah_os_core::memory::flash::pack_words(BYTES);
            write_flash_line($out, &WORDS, BYTES.len());
        }
        #[cfg(not(any(target_arch = "xtensa", test)))]
        {
            let _ = $out.write_str(concat!($line, "\n"));
        }
    }};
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

fn cmd_help(_: &str, out: &mut dyn Write) {
    static_line!(out, "GienahOS Shell Commands:");
    static_line!(
        out,
        "  help                       - Show available commands"
    );
    static_line!(
        out,
        "  ps                         - List active tasks & stack watermarks"
    );
    static_line!(
        out,
        "  free                       - Show RTOS heap memory usage"
    );
    static_line!(
        out,
        "  uptime                     - Show OS ticks & context switches"
    );
    static_line!(
        out,
        "  dev [list|scan|detach X]   - Inspect / hot-plug scan registered devices"
    );
    static_line!(
        out,
        "  gpio <mode|set|tog|get> .. - Control onboard GPIO pins"
    );
    static_line!(
        out,
        "  pwm <set|off|get> ..       - Control PWM (duty 0..1000 permille)"
    );
    static_line!(
        out,
        "  adc [ch]                   - Sample analog raw & mV on ADC channel"
    );
    static_line!(
        out,
        "  i2c scan [bus]             - Probe I2C bus (0x08..0x77) for devices"
    );
    static_line!(
        out,
        "  disp <clear|text row msg>  - Control pluggable display (e.g. SSD1306)"
    );
    static_line!(
        out,
        "  wifi <status|connect|disc> - Control pluggable Wi-Fi module"
    );
    static_line!(
        out,
        "  ble <status|adv|send>      - Control pluggable Bluetooth/BLE module"
    );

    // Never block on the UART with IRQs masked. Entries are append-only,
    // and the label and help strings have static lifetimes.
    let count = port::with_critical_section(|| unsafe { (*REGISTRY.0.get()).len });
    for i in 0..count {
        let cmd = port::with_critical_section(|| unsafe { (*REGISTRY.0.get()).cmds[i] });
        let _ = writeln!(out, "  {:<26} - {}", cmd.name, cmd.help);
    }
}

fn cmd_ps(_: &str, out: &mut dyn Write) {
    static_line!(
        out,
        "SLOT  NAME          STATE      PRIO(B/E)  TICKS     STACK(FREE/SIZE)"
    );
    static_line!(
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

fn cmd_free(_: &str, out: &mut dyn Write) {
    let diag = SYSTEM_HEAP.diagnostics();
    let s = diag.stats;
    let _ = writeln!(
        out,
        "Heap: used={} B, free={} B / {} B (min_ever_free={} B, active_allocs={})",
        s.used_bytes, s.free_bytes, s.total_bytes, s.min_ever_free_bytes, s.active_allocations
    );
    let tasks = gienah_kernel::scheduler::task_resource_stats();
    let _ = writeln!(
        out,
        "Tasks={}/{} stacks: static={} B, heap={} B (included), peak={} B, reaped={}",
        tasks.active_tasks,
        tasks.max_tasks,
        tasks.static_stack_bytes,
        tasks.dynamic_stack_bytes,
        tasks.peak_stack_bytes,
        tasks.reaped_tasks
    );
    let _ = writeln!(
        out,
        "Largest block={} B fragmentation={}% free_blocks={} peak_allocs={} failed={}",
        s.max_free_block_bytes,
        s.fragmentation_pct,
        diag.free_blocks,
        diag.peak_active_allocations,
        diag.failed_allocations
    );
    if let Some(aux) = gienah_os_core::memory::platform_heap() {
        let _ = writeln!(
            out,
            "SDK/lwIP heap: free={} B / {} B min={} B largest={} B failed={}",
            aux.free, aux.total, aux.minimum_free, aux.largest, aux.failures
        );
    }
}

fn cmd_uptime(_: &str, out: &mut dyn Write) {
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
            static_line!(out, "SLOT    CLASS     STATE       DRIVER");
            static_line!(out, "------  --------  ----------  --------------------");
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
            static_line!(out, "Probing registered expansion devices:");
            for idx in 0..device::DEVICE_SLOT_COUNT {
                if let Some(d) = device::device_by_index(idx) {
                    if matches!(
                        d.class,
                        DeviceClass::Display
                            | DeviceClass::Wifi
                            | DeviceClass::Bluetooth
                            | DeviceClass::NetStack
                    ) {
                        match device::probe(d.handle, gienah_kernel::Timeout::from_ms(300)) {
                            Ok(state) => {
                                let _ = writeln!(out, "{}={}", d.slot_name, state.as_str());
                            }
                            Err(e) => report_hal_err(d.slot_name, e, out),
                        }
                    }
                }
            }
            static_line!(out, "Hot-plug scan complete");
        }
        "detach" => {
            let name = match rest {
                "disp" => "disp0",
                "wifi" => "wifi0",
                "ble" => "ble0",
                name => name,
            };
            match device::detach_named(name, gienah_kernel::Timeout::from_ms(300)) {
                Ok(()) => {
                    let _ = writeln!(out, "Detached {}", name);
                }
                Err(e) => report_hal_err(name, e, out),
            }
        }

        _ => {
            static_line!(out, "Usage: dev [list | scan | detach <device-name>]");
        }
    }
}

fn cmd_gpio(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_first_word(args);
    let (pin_s, arg2) = split_first_word(rest);
    let Some(pin_u32) = parse_u32(pin_s) else {
        static_line!(out, "Usage: gpio mode <pin> <in|up|out|od> | gpio set <pin> <0|1> | gpio tog <pin> | gpio get <pin>");
        return;
    };
    let Ok(pin) = u8::try_from(pin_u32) else {
        report_hal_err("gpio0", HalError::InvalidChannel, out);
        return;
    };

    match sub {
        "mode" => {
            let mode = match arg2 {
                "in" => PinMode::InputFloating,
                "up" => PinMode::InputPullUp,
                "out" => PinMode::OutputPushPull,
                "od" => PinMode::OutputOpenDrain,
                _ => {
                    static_line!(out, "Mode must be one of: in, up, out, od");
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
                static_line!(out, "Usage: gpio set <pin> <0|1>");
                return;
            };
            if val > 1 {
                static_line!(out, "Usage: gpio set <pin> <0|1>");
                return;
            }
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
            static_line!(out, "Usage: gpio mode <pin> <in|up|out|od> | gpio set <pin> <0|1> | gpio tog <pin> | gpio get <pin>");
        }
    }
}

fn cmd_pwm(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_first_word(args);
    let (ch_s, tail) = split_first_word(rest);
    let Some(ch_u32) = parse_u32(ch_s) else {
        static_line!(
            out,
            "Usage: pwm set <ch> <freq_hz> <duty_0_1000> | pwm off <ch> | pwm get <ch>"
        );
        return;
    };
    let Ok(ch) = u8::try_from(ch_u32) else {
        report_hal_err("pwm0", HalError::InvalidChannel, out);
        return;
    };

    match sub {
        "set" => {
            let (f_s, d_s) = split_first_word(tail);
            let (Some(freq), Some(duty)) = (parse_u32(f_s), parse_u32(d_s)) else {
                static_line!(out, "Usage: pwm set <ch> <freq_hz> <duty_0_1000>");
                return;
            };
            if duty > 1_000 || freq == 0 {
                report_hal_err("pwm0", HalError::InvalidChannel, out);
                return;
            }
            let duty_pm = duty as u16;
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
            static_line!(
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
            Some(v) if v <= u8::MAX as u32 => v as u8,
            _ => {
                static_line!(out, "Usage: adc [channel]");
                return;
            }
        }
    };

    match device::with_adc(|a| {
        let bits = a.resolution_bits();
        let (raw, mv) = a.read_sample(ch)?;
        Ok((bits, raw, mv))
    }) {
        Ok((bits, raw, mv)) => {
            let _ = writeln!(out, "ADC ch{} ({}-bit): raw={} | {} mV", ch, bits, raw, mv);
        }
        Err(e) => report_hal_err("adc0", e, out),
    }
}

fn cmd_i2c(args: &str, out: &mut dyn Write) {
    let (sub, name) = split_first_word(args);
    if sub != "scan" && !sub.is_empty() {
        static_line!(out, "Usage: i2c scan [bus]");
        return;
    }
    let name = if name.is_empty() { "i2c0" } else { name };
    let Some(handle) = device::find(name) else {
        report_hal_err(name, HalError::NotAttached, out);
        return;
    };
    let mut found = [0u8; 32];
    let mut n = 0usize;
    let mut total = 0usize;
    let res = device::with_i2c_handle(handle, gienah_kernel::Timeout::from_ms(300), |bus| {
        for addr in 0x08u8..=0x77u8 {
            if bus.probe_address_result(addr)? {
                total += 1;
                if n < found.len() {
                    found[n] = addr;
                    n += 1;
                }
            }
        }
        Ok(())
    });

    match res {
        Ok(()) => {
            if n == 0 {
                static_line!(out, "I2C scan (0x08..0x77): no devices responded");
            } else {
                let _ = write!(out, "I2C scan found {} device(s):", total);
                for &a in &found[..n] {
                    let _ = write!(out, " 0x{:02X}", a);
                }
                if n < total {
                    let _ = write!(out, " (+{} more)", total - n);
                }
                let _ = writeln!(out);
            }
        }
        Err(e) => report_hal_err(name, e, out),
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
            let Some(row) = parse_u32(row_s).filter(|&row| row < 8) else {
                static_line!(out, "Usage: disp text <row_0_7> <message>");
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
            static_line!(out, "Usage: disp clear | disp text <row_0_7> <message>");
        }
    }
}

fn cmd_wifi(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_first_word(args);
    match sub {
        "" | "status" => match device::wifi_status() {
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
                static_line!(out, "Usage: wifi connect <ssid> <password>");
                return;
            }
            match device::wifi_connect(ssid, pwd) {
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
        "disc" | "disconnect" => match device::wifi_disconnect() {
            Ok(()) => {
                static_line!(out, "Wi-Fi disconnected");
            }
            Err(e) => report_hal_err("wifi0", e, out),
        },
        _ => {
            static_line!(
                out,
                "Usage: wifi [status | connect <ssid> <pass> | disconnect]"
            );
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
            static_line!(out, "Usage: ble [status | adv <name> | send <text>]");
        }
    }
}

/// Hide arguments after the named subcommand and `public_args` visible words,
/// including the first secret character after their separating space.
pub fn secret_after_subcommand(args_prefix: &[u8], subcommand: &[u8], public_args: usize) -> bool {
    let mut fields = args_prefix.split(|b| *b == b' ').filter(|v| !v.is_empty());
    if fields.next() != Some(subcommand) {
        return false;
    }
    for _ in 0..public_args {
        if fields.next().is_none() {
            return false;
        }
    }
    args_prefix.last() == Some(&b' ') || fields.next().is_some()
}

// Derive the echo policy from the current prefix so backspace and repeated
// spaces cannot leave the shell in the wrong input mode.
fn secret_follows(prefix: &[u8]) -> bool {
    let Some(start) = prefix.iter().position(|&b| b != b' ') else {
        return false;
    };
    let prefix = &prefix[start..];
    let Some(separator) = prefix.iter().position(|&b| b == b' ') else {
        return false;
    };
    let command = &prefix[..separator];
    let args_prefix = &prefix[separator + 1..];
    if command == b"wifi" {
        return secret_after_subcommand(args_prefix, b"connect", 1);
    }
    let secret = port::with_critical_section(|| unsafe {
        let reg = &*REGISTRY.0.get();
        reg.cmds[..reg.len]
            .iter()
            .find(|entry| entry.name.as_bytes() == command)
            .and_then(|entry| entry.secret)
    });
    match secret {
        Some(rule) => rule(args_prefix),
        None => false,
    }
}

struct Input {
    buf: [u8; LINE_BUF_CAP],
    len: usize,
    discard: Option<&'static str>,
    previous_cr: bool,
}

impl Input {
    const fn new() -> Self {
        Self {
            buf: [0; LINE_BUF_CAP],
            len: 0,
            discard: None,
            previous_cr: false,
        }
    }

    fn consume(&mut self, b: u8) {
        let ignore_lf = self.previous_cr && b == b'\n';
        self.previous_cr = b == b'\r';
        if ignore_lf {
            return;
        }
        match b {
            b'\r' | b'\n' => {
                console::write_fmt(format_args!("\n"));
                if let Some(reason) = self.discard.take() {
                    console::write_fmt(format_args!("{}, command discarded\n", reason));
                } else if let Ok(line) = core::str::from_utf8(&self.buf[..self.len]) {
                    execute_line(line);
                }
                self.buf[..self.len].fill(0);
                self.len = 0;
                console::write_fmt(format_args!("gienah> "));
            }
            _ if self.discard.is_some() => {}
            0x08 | 0x7F if self.len != 0 => {
                self.len -= 1;
                self.buf[self.len] = 0;
                console::write_fmt(format_args!("\x08 \x08"));
            }
            0x20..=0x7E if self.len < LINE_BUF_CAP => {
                let echo = if secret_follows(&self.buf[..self.len]) {
                    b'*'
                } else {
                    b
                };
                self.buf[self.len] = b;
                self.len += 1;
                console::write_byte(echo);
            }
            0x20..=0x7E => self.discard = Some("Line too long"),
            _ => {}
        }
    }

    fn poll(&mut self) -> bool {
        self.poll_from(console::try_read_byte_checked)
    }

    fn poll_from(&mut self, mut read: impl FnMut() -> Result<Option<u8>, HalError>) -> bool {
        // The SDK must regain control even when RX is continually ready.
        for index in 0..64 {
            match read() {
                Ok(Some(b)) => self.consume(b),
                Err(HalError::ProtocolError) => {
                    self.previous_cr = false;
                    self.discard = Some("UART RX error");
                }
                _ => return index != 0,
            }
        }
        true
    }
}

#[cfg(feature = "alloc")]
fn shell_task_main(_arg: *mut ()) {
    let mut input = Input::new();
    let heartbeat = if watchdog::status().enabled {
        Some(watchdog::subscribe_named("os_shell", 10_000).expect("shell heartbeat"))
    } else {
        None
    };
    console::write_fmt(format_args!("\ngienah> "));
    loop {
        if let Some(client) = &heartbeat {
            client.pulse();
        }
        if !input.poll() {
            delay_ms(10);
        } else {
            delay_ms(1);
        }
    }
}

// Taking the value avoids holding a global &mut during arbitrary callbacks.
struct NbShell(UnsafeCell<Option<Input>>);
unsafe impl Sync for NbShell {}
static NB_SHELL: NbShell = NbShell(UnsafeCell::new(Some(Input::new())));

pub fn start_nonblocking_shell() {
    port::with_critical_section(|| unsafe {
        if let Some(input) = (*NB_SHELL.0.get()).as_mut() {
            *input = Input::new();
        }
    });
    console::write_fmt(format_args!("\ngienah> "));
}

pub fn poll_nonblocking_shell() {
    let Some(mut input) = port::with_critical_section(|| unsafe { (*NB_SHELL.0.get()).take() })
    else {
        return;
    };
    input.poll();
    port::with_critical_section(|| unsafe { *NB_SHELL.0.get() = Some(input) });
}

#[cfg(feature = "alloc")]
pub fn spawn_shell_task(priority: Priority, stack_bytes: usize) -> Result<TaskId, KernelError> {
    gienah_kernel::spawn(
        "os_shell",
        priority,
        stack_bytes,
        shell_task_main,
        ptr::null_mut(),
    )
}

#[cfg(all(feature = "test-hooks", not(target_os = "none")))]
#[doc(hidden)]
pub fn reset_for_test() {
    port::with_critical_section(|| unsafe {
        (*REGISTRY.0.get()).len = 0;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_lines_preserve_utf8_newlines_and_the_final_word() {
        extern crate std;
        let mut out = std::string::String::new();
        static_line!(&mut out, "abc");
        static_line!(&mut out, "运行时间");
        assert_eq!(out, "abc\n运行时间\n");
        out.clear();
        execute_line_to("gpio", &mut out);
        assert_eq!(out, "Usage: gpio mode <pin> <in|up|out|od> | gpio set <pin> <0|1> | gpio tog <pin> | gpio get <pin>\n");
    }

    #[test]
    fn rx_loss_discards_the_entire_command_and_recovers_after_crlf() {
        use core::sync::atomic::{AtomicUsize, Ordering};
        static EXECUTED: AtomicUsize = AtomicUsize::new(0);
        register_command("rx-check", "", |_, _| {
            EXECUTED.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
        let mut input = Input::new();
        let mut bytes = b"rx-"
            .iter()
            .copied()
            .map(Ok)
            .chain([Err(HalError::ProtocolError)])
            .chain(b"check\r\n".iter().copied().map(Ok));
        input.poll_from(|| bytes.next().transpose());
        assert_eq!(EXECUTED.load(Ordering::Relaxed), 0);
        let mut valid = b"rx-check\r\n".iter().copied();
        input.poll_from(|| Ok(valid.next()));
        assert_eq!(EXECUTED.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn serial_echo_hides_credentials_and_tracks_backspace() {
        let handler: ShellCmdFn = |_, _| {};
        register_command_with_secret("network", "", handler, |prefix| {
            secret_after_subcommand(prefix, b"join", 1)
        })
        .unwrap();
        for line in [
            "network join Test ",
            "network  join  Lab ",
            "  wifi  connect  Lab ",
            "network join Test a",
            "wifi connect Lab pass word",
        ] {
            assert!(secret_follows(line.as_bytes()));
        }
        for line in [
            "network join Test",
            "wifi connect ",
            "network status 127.0.0.1 ",
            "network join ",
            "unregistered join Lab ",
            "wifi status",
        ] {
            assert!(!secret_follows(line.as_bytes()));
        }
        // Backspace removes the separating space, allowing editing of the
        // public field again. Re-registration updates the echo policy too.
        assert!(!secret_follows(b"network join Test"));
        register_command("network", "", handler).unwrap();
        assert!(!secret_follows(b"network join Test "));
        assert!(secret_follows(b"wifi connect Lab "));
    }
}
