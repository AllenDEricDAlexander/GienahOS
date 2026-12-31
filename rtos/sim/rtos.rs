//! Guest-side checks using the actual interrupt controller, scheduler and
//! allocator. Compiled only into the QEMU diagnostic shell without IoT/demo.
use crate::{cell::SyncCell, notification, power, timer, EventGroup, EventWaitMode, TimerMode};
use core::fmt::Write;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use gienah_kernel::{
    current_task_id, delay_ticks, spawn, task_info, tick_count, KernelError, Mutex, Queue, TaskId,
    Timeout, SYSTEM_HEAP,
};

static STOP: AtomicBool = AtomicBool::new(false);
static WORK: AtomicU32 = AtomicU32::new(0);
static LOCK: Mutex<u8> = Mutex::new(0);
static OTHER: Mutex<u8> = Mutex::new(0);
static FLAGS: EventGroup = EventGroup::new(0);
static RESULTS: Queue<u32, 4> = Queue::new();
static SIGNAL_TARGET: SyncCell<Option<TaskId>> = SyncCell::new(None);
#[cfg(target_arch = "riscv64")]
const STACK: usize = 2560;
#[cfg(not(target_arch = "riscv64"))]
const STACK: usize = 1408;

fn timer_irq(_: *mut ()) {
    if gienah_kernel::port::in_interrupt() {
        if let Some(Some(id)) = SIGNAL_TARGET.try_with(|slot| *slot) {
            let _ = notification::notify_from_isr(id, 1);
        }
    }
}

#[cfg(target_arch = "xtensa")]
fn check_delayed_tick() -> Result<(), KernelError> {
    use gienah_kernel::port::{with_critical_section, xtensa_lx106::read_ccount};
    // The QEMU lx60 board drives CCOUNT at 50 MHz. Simulate a late timer
    // interrupt and require the first dispatch to account for every interval.
    const INTERVAL: u32 = 50_000_000 / gienah_kernel::config::TICK_RATE_HZ;
    let before = with_critical_section(|| {
        let before = tick_count();
        let start = read_ccount();
        while read_ccount().wrapping_sub(start) < 6 * INTERVAL {
            core::hint::spin_loop();
        }
        before
    });
    let end = read_ccount();
    while tick_count() == before && read_ccount().wrapping_sub(end) < INTERVAL {
        core::hint::spin_loop();
    }
    if tick_count().wrapping_sub(before) < 6 {
        return Err(KernelError::Timeout);
    }
    Ok(())
}

#[cfg(target_arch = "riscv64")]
fn check_delayed_tick() -> Result<(), KernelError> {
    use gienah_kernel::port::{
        riscv64::{mtime_hz, read_mtime},
        with_critical_section,
    };
    let interval = (mtime_hz() / gienah_kernel::config::TICK_RATE_HZ) as u64;
    let before = with_critical_section(|| {
        let before = tick_count();
        let start = read_mtime();
        while read_mtime().wrapping_sub(start) < 6 * interval {
            core::hint::spin_loop();
        }
        before
    });
    let end = read_mtime();
    while tick_count() == before && read_mtime().wrapping_sub(end) < interval {
        core::hint::spin_loop();
    }
    if tick_count().wrapping_sub(before) < 6 {
        return Err(KernelError::Timeout);
    }
    Ok(())
}

fn check_notifications(me: TaskId) -> Result<(), KernelError> {
    let alarm = timer::create("notify", 4, TimerMode::OneShot, timer_irq, null_mut())?;
    let result = (|| {
        SIGNAL_TARGET
            .try_with(|slot| *slot = Some(me))
            .ok_or(KernelError::WouldBlock)?;
        notification::notify(me, 2)?;
        timer::start(alarm)?;
        if notification::wait(1, Timeout::Ticks(100))? != 1
            || notification::wait(2, Timeout::Immediate)? != 2
            || notification::wait(1, Timeout::Ticks(2)) != Err(KernelError::Timeout)
        {
            return Err(KernelError::Timeout);
        }
        Ok(())
    })();
    timer::delete(alarm)?;
    SIGNAL_TARGET.try_with(|slot| *slot = None);
    result
}

fn high(_: *mut ()) {
    // Spawn can dispatch this task before the shell has even created
    // the CPU-bound worker. Measure preemption only after that worker
    // has actually run. It never makes a kernel call or yields.
    let setup = tick_count();
    while WORK.load(Ordering::Acquire) == 0 {
        if tick_count().wrapping_sub(setup) >= 100 {
            STOP.store(true, Ordering::Release);
            let _ = RESULTS.try_send(0);
            return;
        }
        delay_ticks(1);
    }
    let start = tick_count();
    delay_ticks(25);
    STOP.store(true, Ordering::Release);
    let _ = RESULTS.try_send(tick_count().wrapping_sub(start));
}

fn busy(_: *mut ()) {
    let mut spins = 0u32;
    // No calls into the kernel, no cooperative yield.
    while !STOP.load(Ordering::Acquire) {
        spins = spins.saturating_add(1);
        WORK.store(spins, Ordering::Release);
    }
}

fn lock_waiter(_: *mut ()) {
    if let Ok(mut guard) = LOCK.lock(Timeout::Ticks(100)) {
        *guard = 1;
    }
}

fn flag_waiter(_: *mut ()) {
    let bits = FLAGS.wait_bits(0b11, EventWaitMode::All, true, Timeout::Ticks(100));
    let _ = RESULTS.try_send(bits.unwrap_or(0));
}

fn check(stage: &mut &'static str, late_worker: bool) -> Result<(u32, u32, u32), KernelError> {
    let me = current_task_id().ok_or(KernelError::NotInTaskContext)?;
    let baseline = SYSTEM_HEAP.stats();
    let before = gienah_kernel::task_resource_stats();
    let base = task_info(me)?.base_priority;
    if baseline.free_bytes < 2 * (STACK + 64) || before.active_tasks + 2 > before.max_tasks {
        return Err(KernelError::OutOfMemory);
    }
    while RESULTS.try_receive().is_some() {}
    *stage = "preemption";
    STOP.store(false, Ordering::Release);
    WORK.store(0, Ordering::Release);
    spawn("preempt", 9, STACK, high, null_mut())?;
    if late_worker {
        // Deliberately create the second task after the old 25-tick
        // observation window would have ended.
        delay_ticks(30);
    }
    spawn("busy", 5, STACK, busy, null_mut())?;
    let elapsed = RESULTS.receive(Timeout::Ticks(150))?;
    delay_ticks(4); // let idle reclaim both stacks
    if elapsed < 25 {
        return Err(KernelError::Timeout);
    }

    *stage = "mutex";
    let mut contested = LOCK.try_lock()?;
    *contested = 0;
    let unrelated = OTHER.try_lock()?;
    spawn("lock_wait", 10, STACK, lock_waiter, null_mut())?;
    delay_ticks(2);
    let inherited = task_info(me)?.effective_priority;
    drop(unrelated);
    if inherited != 10 || task_info(me)?.effective_priority != inherited {
        return Err(KernelError::InvalidPriority);
    }
    drop(contested);
    delay_ticks(4);
    if task_info(me)?.effective_priority != base || *LOCK.try_lock()? != 1 {
        return Err(KernelError::NotOwner);
    }

    *stage = "events";
    FLAGS.clear_bits(u32::MAX);
    spawn("flags1", 8, STACK, flag_waiter, null_mut())?;
    spawn("flags2", 7, STACK, flag_waiter, null_mut())?;
    delay_ticks(2);
    FLAGS.set_bits(1);
    if !RESULTS.is_empty() {
        return Err(KernelError::WouldBlock);
    }
    FLAGS.set_bits(2);
    for _ in 0..2 {
        if RESULTS.receive(Timeout::Ticks(150))? != 3 {
            return Err(KernelError::Timeout);
        }
    }
    if FLAGS.get_bits() != 0 {
        return Err(KernelError::WouldBlock);
    }
    delay_ticks(5);
    *stage = "idle";
    let lock = power::stay_awake();
    let sleeps = power::idle_waits();
    delay_ticks(3);
    if power::idle_waits() != sleeps {
        return Err(KernelError::WouldBlock);
    }
    drop(lock);
    delay_ticks(3);
    *stage = "notifications";
    check_notifications(me)?;
    #[cfg(any(target_arch = "xtensa", target_arch = "riscv64"))]
    {
        *stage = "elapsed_ticks";
        check_delayed_tick()?;
    }
    *stage = "reaping";
    let reaped = gienah_kernel::task_resource_stats()
        .reaped_tasks
        .wrapping_sub(before.reaped_tasks);
    if reaped != 5
        || power::idle_waits() == sleeps
        || SYSTEM_HEAP.stats().free_bytes != baseline.free_bytes
    {
        return Err(KernelError::OutOfMemory);
    }
    Ok((elapsed, WORK.load(Ordering::Acquire), reaped))
}

pub fn command(args: &str, out: &mut dyn Write) {
    let late_worker = match args.trim() {
        "" => false,
        "late-worker" => true,
        _ => {
            let _ = writeln!(out, "Usage: rt-test [late-worker]");
            return;
        }
    };
    let mut stage = "resources";
    let start = tick_count();
    match check(&mut stage, late_worker) {
        Ok((elapsed, spins, reaped)) => {
            let _ = writeln!(
                out,
                "RT PASS ticks={} spins={} mutex=10 flags=2 reaped={} idle=ok heap=restored notify=irq timeout=ok",
                elapsed, spins, reaped
            );
        }
        Err(e) => {
            let _ = writeln!(
                out,
                "RT FAIL {:?} stage={} elapsed={} spins={}",
                e,
                stage,
                tick_count().wrapping_sub(start),
                WORK.load(Ordering::Acquire)
            );
        }
    }
}
