//! The loader owns image selection. The RTOS acknowledges a trial only after
//! its scheduler, idle task, clock and startup services have made progress.
#[cfg(feature = "shell")]
use core::fmt::Write;
#[cfg(target_arch = "xtensa")]
use gienah_bootloader_esp8266 as boot;
#[cfg(target_arch = "arm")]
use gienah_bootloader_stm32 as boot;
#[cfg(feature = "shell")]
use gienah_os::shell;
#[cfg(feature = "qemu")]
use gienah_os::{device, kernel, power, watchdog};

pub fn init() {
    #[cfg(all(target_arch = "arm", feature = "qemu", not(feature = "watchdog")))]
    kernel::set_idle_hook(Some(boot::service_watchdog));
    #[cfg(target_arch = "xtensa")]
    if let Some(build) = option_env!("GIENAH_BOOT_LABEL") {
        gienah_os::kinfo!("LX106 slot build={}", build);
    }
    let state = boot::boot_state().expect("invalid boot journal");
    gienah_os::kinfo!(
        "Boot active={:?} trial={}",
        state.active,
        state.trial.is_some()
    );

    #[cfg(feature = "shell")]
    shell::register_command("boot", "Show boot slot and trial state", status)
        .expect("boot command");

    // A single-slot QEMU board cannot start a trial. Keep its RAM available
    // for the simulated NOR instead of linking the unused trial task stack.
    #[cfg(all(target_arch = "arm", feature = "qemu"))]
    if boot::SLOT_B.is_none() {
        return;
    }
    #[cfg(feature = "qemu")]
    if state.trial.is_some() {
        // This one-shot stack is not taken from the steady-state task heap.
        #[cfg(target_arch = "arm")]
        const CHECK_STACK: usize = 1536;
        #[cfg(target_arch = "xtensa")]
        const CHECK_STACK: usize = 3072;
        static mut STACK: [u8; CHECK_STACK] = [0; CHECK_STACK];
        let stack = unsafe { &mut *core::ptr::addr_of_mut!(STACK) };
        kernel::spawn_static("boot_check", 3, stack, check, core::ptr::null_mut())
            .expect("boot check");
    }
}

#[cfg(feature = "qemu")]
fn check(_: *mut ()) {
    let start = kernel::tick_count();
    kernel::delay_ms(250);
    let wd = watchdog::status();
    if kernel::tick_count().wrapping_sub(start) < 250
        || power::idle_waits() == 0
        || (wd.enabled && (wd.expired || wd.feeds == 0))
        || device::find("uart0").is_none()
        || device::find("gpio0").is_none()
    {
        boot::reset();
    }
    if boot::confirm_boot().is_err() {
        boot::reset();
    }
    gienah_os::kinfo!("RTOS trial confirmed");
}

#[cfg(feature = "shell")]
fn status(args: &str, out: &mut dyn Write) {
    let Ok(state) = boot::boot_state() else {
        let _ = writeln!(out, "Boot journal error");
        return;
    };
    #[cfg(feature = "qemu")]
    match args {
        "trial" => {
            let next = if state.active == boot::Slot::A {
                boot::Slot::B
            } else {
                boot::Slot::A
            };
            if boot::request_trial(next).is_ok() {
                boot::reset();
            }
            let _ = writeln!(out, "Trial refused");
            return;
        }
        "reboot" => boot::reset(),
        _ => {}
    }
    let _ = args;
    let _ = writeln!(
        out,
        "Boot active={:?} crc={:08x} trial={}",
        state.active,
        state.active_crc,
        state.trial.is_some()
    );
}
