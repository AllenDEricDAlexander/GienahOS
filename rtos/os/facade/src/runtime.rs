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
    shell::register_command("sys", "RTOS status | timers | periodic | watchdog", system)?;
    shell::register_command("parts", "Validated NOR partition map", partitions)?;
    #[cfg(feature = "fs")]
    shell::files::register_shell()?;
    Ok(())
}

#[cfg(all(feature = "alloc", feature = "shell"))]
pub fn start_shell() -> Result<(), KernelError> {
    diagnostics()?;
    // Only the generic QEMU shell can reserve two additional task slots
    // for the preemption test. Product shells register diagnostics alone.
    #[cfg(all(feature = "qemu", not(feature = "demo"), not(feature = "iot-base")))]
    shell::register_command(
        "rt-test",
        "QEMU IRQ, mutex, event and task reclamation checks",
        crate::qemu_sim::rtos::command,
    )?;
    // Includes the maximum command stack including formatting and device locking.
    let bytes = if cfg!(target_arch = "riscv64") {
        4608
    } else if cfg!(target_arch = "xtensa") {
        3328
    } else {
        2304
    };
    shell::spawn_shell_task(2, bytes)?;
    Ok(())
}

#[cfg(feature = "shell")]
fn system(args: &str, out: &mut dyn Write) {
    match args.trim() {
        "" => {}
        "timers" => {
            let t = timer::diagnostics();
            let _ = writeln!(out, "Timers registered={} active={} dispatching={} callbacks={} missed={} max_late_ticks={}",
                t.registered, t.active, t.dispatching, t.callbacks, t.missed_periods, t.max_lateness_ticks);
            return;
        }
        #[cfg(not(feature = "sdk-hosted"))]
        "periodic" => return periodic_tasks(out),
        #[cfg(not(feature = "sdk-hosted"))]
        "watchdog" => return heartbeats(out),
        #[cfg(feature = "sdk-hosted")]
        "periodic" | "watchdog" => {
            let _ = writeln!(out, "Scheduler and watchdog owner=SDK");
            return;
        }
        _ => {
            let _ = writeln!(out, "Usage: sys [timers|periodic|watchdog]");
            return;
        }
    }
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

#[cfg(all(feature = "shell", not(feature = "sdk-hosted")))]
fn periodic_tasks(out: &mut dyn Write) {
    let mut count = 0;
    for slot in 1..gienah_kernel::config::MAX_TASKS {
        let Some((id, name)) = gienah_kernel::scheduler::task_identity(slot) else {
            continue;
        };
        if let Some(s) = crate::periodic::stats(id) {
            let _ = writeln!(
                out,
                "{} runs={} skipped={} max_start_delay_ticks={} max_elapsed_ticks={}",
                name,
                s.completed_runs,
                s.skipped_releases,
                s.max_start_delay_ticks,
                s.max_elapsed_ticks
            );
            count += 1;
        }
    }
    let _ = writeln!(out, "Periodic tasks={}", count);
}

#[cfg(all(feature = "shell", not(feature = "sdk-hosted")))]
fn heartbeats(out: &mut dyn Write) {
    let mut clients = [watchdog::ClientStatus::default(); watchdog::MAX_CLIENTS];
    let wd = watchdog::diagnostics(&mut clients);
    if let Some(miss) = wd.first_expired {
        let _ = writeln!(
            out,
            "First expired={} at={} age_ticks={} budget_ticks={}",
            miss.name, miss.detected_at, miss.age_ticks, miss.budget_ticks
        );
    }
    for c in &clients[..wd.status.clients] {
        let _ = writeln!(
            out,
            "{} age_ticks={} budget_ticks={}",
            c.name, c.age_ticks, c.budget_ticks
        );
    }
    let _ = writeln!(
        out,
        "Watchdog clients={} expired={}",
        wd.status.clients, wd.status.expired
    );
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
