//! Wire the Puzhong F103-Z400 inputs and outputs to the panel application.
//! These tasks never borrow the display, the SRAM bus or the shell's LED1.
use super::{platform, DISPLAY};
use cortex_m::singleton;
use gienah_os::{prelude::*, shell, watchdog};
use gienah_panel::{
    tasks::{KeyTask, SignalTask},
    Panel,
};

pub struct Pins {
    pub keys: platform::Keys,
    pub signals: platform::Signals,
}

pub(super) static APP: Panel = Panel::new();

pub fn start(pins: Pins) -> Result<(), KernelError> {
    let heartbeat = || -> Result<_, KernelError> {
        if cfg!(feature = "watchdog") {
            Ok(Some(watchdog::subscribe(1000)?))
        } else {
            Ok(None)
        }
    };
    let inputs = KeyTask::new(&APP, pins.keys, heartbeat()?);
    let outputs = SignalTask::new(&APP, pins.signals, heartbeat()?);
    let keys = singleton!(: KeyTask<platform::Keys> = inputs).unwrap();
    let signals = singleton!(: SignalTask<platform::Signals> = outputs).unwrap();
    keys.start(singleton!(: [u8; 768] = [0; 768]).unwrap())?;
    signals.start(singleton!(: [u8; 768] = [0; 768]).unwrap())?;

    shell::register_command(
        "panel",
        "status | slow | fast | double | on | off | sos | next | prev",
        |args, out| APP.command(args, out),
    )?;
    shell::register_command(
        "stats",
        "Panel input, signal and display counters",
        |_, out| {
            APP.command("status", out);
            DISPLAY.command("", out);
        },
    )?;
    Ok(())
}
