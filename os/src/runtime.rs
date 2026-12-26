//! Lightweight firmware startup. Shell and timers do not depend on demo
//! tasks or on the IoT protocol stack.
use crate::device;
#[cfg(feature = "shell")]
use crate::{power, shell, storage, timer, watchdog};
#[cfg(feature = "shell")]
use core::fmt::Write;
#[cfg(feature = "shell")]
use gienah_kernel::KernelError;

pub fn probe() {
    let _ = device::probe_all();
}

/// Register commands before the first task or SDK poll.
#[cfg(feature = "shell")]
pub fn diagnostics() -> Result<(), KernelError> {
    shell::register_command(
        "sys",
        "RTOS services, memory, sleep and watchdog status",
        system,
    )?;
    shell::register_command("parts", "Validated NOR partition map", partitions)?;
    #[cfg(all(
        feature = "qemu",
        feature = "alloc",
        not(feature = "demo"),
        not(feature = "iot-base")
    ))]
    shell::register_command(
        "rt-test",
        "QEMU IRQ, mutex, event and task reclamation checks",
        crate::qemu_sim::rtos::command,
    )?;
    #[cfg(feature = "fs")]
    shell::files::register_shell()?;
    Ok(())
}

#[cfg(all(feature = "alloc", feature = "shell"))]
pub fn start_shell() -> Result<(), KernelError> {
    diagnostics()?;
    // Includes the maximum command stack including formatting and device locking.
    let bytes = if cfg!(target_arch = "xtensa") {
        3328
    } else {
        2304
    };
    shell::spawn_shell_task(2, bytes)?;
    Ok(())
}

#[cfg(feature = "shell")]
fn system(_args: &str, out: &mut dyn Write) {
    let runner = if cfg!(feature = "sdk-hosted") {
        "sdk"
    } else {
        "rtos"
    };
    let _ = writeln!(
        out,
        "Runtime={} web={} mqtt={} ota={} fs={}",
        runner,
        cfg!(feature = "web"),
        cfg!(feature = "mqtt"),
        cfg!(feature = "ota"),
        cfg!(feature = "fs")
    );
    use gienah_kernel::config::{MAX_TASKS, TICK_RATE_HZ, TIME_SLICE_TICKS};
    let _ = writeln!(
        out,
        "Limits tasks={} tick_hz={} slice={}",
        MAX_TASKS, TICK_RATE_HZ, TIME_SLICE_TICKS
    );
    let _ = writeln!(
        out,
        "Timers={}/{} wait={} wake_locks={}",
        timer::active_count(),
        gienah_kernel::config::MAX_TIMERS,
        power::idle_waits(),
        power::wake_locks()
    );
    if cfg!(feature = "sdk-hosted") {
        let _ = writeln!(out, "Watchdog owner=SDK");
    } else {
        let wd = watchdog::status();
        let _ = writeln!(
            out,
            "Watchdog enabled={} clients={} feeds={} expired={}",
            wd.enabled, wd.clients, wd.feeds, wd.expired
        );
    }
    if let Ok(cause) = device::with_sys_control(|s| Ok(s.reset_reason())) {
        let _ = writeln!(out, "Reset={}", cause);
    }
}

#[cfg(feature = "shell")]
fn partitions(_: &str, out: &mut dyn Write) {
    match storage::layout() {
        Ok(m) => {
            let _ = write!(out, "NOR {}B sector={}B ", m.capacity, m.sector);
            if m.data_only() {
                let _ = writeln!(out, "config=off ota=off");
            } else {
                let _ = writeln!(
                    out,
                    "config={:#x},{:#x} ota={:#x}+{}",
                    m.config[0].start, m.config[1].start, m.ota.start, m.ota.len
                );
            }
            if let Some(log) = m.log {
                let _ = writeln!(out, "log={:#x}+{}", log.start, log.len);
            }
            if let Some([a, b]) = m.files {
                let _ = writeln!(out, "files={:#x},{:#x}", a.start, b.start);
            }
        }
        Err(e) => {
            let _ = writeln!(out, "NOR unavailable: {:?}", e);
        }
    }
}

/// Synchronize one external SDK clock update before polling any services.
/// All missed periodic expirations are coalesced into a single callback.
#[cfg(feature = "sdk-hosted")]
pub fn external_tick(now: u32) {
    gienah_kernel::set_external_tick_count(now);
}
