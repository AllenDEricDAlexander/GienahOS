//! Wire the Puzhong F103-Z400 inputs and outputs to the panel application.
//! These tasks never borrow the display, the SRAM bus or the shell's LED1.
use super::{platform, FlashStatus, DISPLAY};
#[cfg(feature = "panel-link")]
pub(super) mod link;
#[cfg(feature = "panel-link")]
pub(super) mod vision;
use cortex_m::singleton;
use gienah_os::{prelude::*, shell, watchdog};
use gienah_panel::{
    peripherals::{PeripheralTask, Ports},
    sensing::{SensorTask, Sensors},
    tasks::{KeyTask, SignalTask},
    Panel,
};
use gienah_service::tft::monitor::{BoardInfo, Snapshot};

type Devices = PeripheralTask<platform::Rtc, platform::Inputs, platform::Touch, platform::Lights>;
pub struct Pins {
    pub peripherals: Ports<platform::Rtc, platform::Inputs, platform::Touch, platform::Lights>,
    pub light: platform::Light,
    pub keys: platform::Keys,
    pub signals: platform::Signals,
    #[cfg(feature = "panel-link")]
    pub link_uart: gienah_stm32f1_hal::PanelUart,
    #[cfg(all(feature = "panel-link", not(feature = "qemu")))]
    pub vision_uart: gienah_stm32f1_hal::VisionUart,
    #[cfg(feature = "panel-link")]
    pub link_boot: u32,
    #[cfg(feature = "panel-link")]
    pub link_boot_saved: bool,
}

pub(super) static APP: Panel = Panel::new();

static SENSORS: Sensors = Sensors::new();
static IO: Devices = PeripheralTask::new(&APP, &SENSORS, |page, calibration| {
    DISPLAY.accepts_touch(page, calibration)
});

fn snapshot() -> Snapshot {
    let led1 = super::with_controls(|io| Ok(io.led1.is_on())).unwrap_or(false);
    APP.snapshot(&SENSORS, led1)
}

pub(super) fn live() -> Snapshot {
    let snapshot = snapshot();
    #[cfg(feature = "panel-link")]
    let snapshot = Snapshot {
        link: Some(link::view()),
        vision: Some(vision::view()),
        ..snapshot
    };
    snapshot
}

#[cfg(any(feature = "qemu-link", feature = "panel-link"))]
fn sample() -> gienah_service::panel_link::Sample {
    let s = snapshot();
    gienah_service::panel_link::Sample {
        brightness: s.panel.brightness,
        light: s.light,
        watchdog_ok: s.watchdog == Some(true),
        tasks: s.tasks,
        tick_ms: gienah_kernel::tick_count(),
        heap_used: s.heap_used,
        heap_total: s.heap_total,
        mcu_temp: s.panel.mcu_temp_centi_c,
        motion_temp: s.motion.map(|m| m.temp_centi_c),
        accel_mg: s.motion.map(|m| m.accel_mg),
        gyro_mdps: s.motion.map(|m| m.gyro_mdps),
        mode: s.panel.mode,
        lights: s.panel.lights,
        buzzer: s.buzzer,
        knob: s.panel.knob_linked,
    }
}

/// Address differences measure image bytes through the last initialised
/// datum, and SRAM through .uninit, including static stacks and the OS heap.
pub fn board_info(flash: &FlashStatus, eeprom: bool, reset: &'static str) -> BoardInfo {
    extern "C" {
        static __vector_table: u8;
        static __sidata: u8;
        static __sdata: u8;
        static __edata: u8;
        static __euninit: u8;
    }
    let data = core::ptr::addr_of!(__sdata) as u32;
    let image = core::ptr::addr_of!(__sidata) as u32 - core::ptr::addr_of!(__vector_table) as u32;
    let used = image + (core::ptr::addr_of!(__edata) as u32 - data);
    BoardInfo {
        reset,
        flash_used: used,
        flash_total: if cfg!(feature = "qemu") {
            256 * 1024
        } else {
            512 * 1024
        },
        static_ram: core::ptr::addr_of!(__euninit) as u32 - data,
        ram_total: 64 * 1024,
        nor: match flash {
            FlashStatus::Online(name, _) => Some(name),
            FlashStatus::Offline(_, _) => None,
        },
        eeprom,
        simulated: cfg!(feature = "qemu"),
    }
}

pub fn start(pins: Pins) -> Result<(), KernelError> {
    // FAT directory operations and EEPROM readback need more stack than the
    // generic ARM Shell. This stack comes from the existing panel heap.
    gienah_os::runtime::diagnostics()?;
    #[cfg(not(feature = "qemu-link"))]
    shell::spawn_shell_task(2, 5120)?;
    #[cfg(feature = "qemu-link")]
    gienah_os::qemu_sim::panel_link::start_panel(sample, |value| IO.set_brightness(value).ok())?;
    let heartbeat = |name: &'static str| -> Result<_, KernelError> {
        if cfg!(feature = "watchdog") {
            Ok(Some(watchdog::subscribe_named(name, 1000)?))
        } else {
            Ok(None)
        }
    };
    let inputs = KeyTask::new(&APP, pins.keys, heartbeat(KeyTask::<platform::Keys>::NAME)?);
    let outputs = SignalTask::new(
        &APP,
        pins.signals,
        heartbeat(SignalTask::<platform::Signals>::NAME)?,
    );
    let keys = singleton!(: KeyTask<platform::Keys> = inputs).unwrap();
    let signals = singleton!(: SignalTask<platform::Signals> = outputs).unwrap();
    keys.start(singleton!(: [u8; 768] = [0; 768]).unwrap())?;
    signals.start(singleton!(: [u8; 768] = [0; 768]).unwrap())?;

    let bus = gienah_os::device::find("i2c0").expect("panel bus");
    let sensor = SensorTask::new(
        &SENSORS,
        pins.light,
        bus,
        heartbeat(SensorTask::<platform::Light>::NAME)?,
    );
    let task = singleton!(: SensorTask<platform::Light> = sensor).unwrap();
    task.start(singleton!(: [u8; 2048] = [0; 2048]).unwrap())?;
    IO.attach(pins.peripherals, bus, heartbeat(Devices::NAME)?);
    IO.start(singleton!(: [u8; 3072] = [0; 3072]).unwrap())?;
    #[cfg(feature = "panel-link")]
    {
        if !pins.link_boot_saved {
            kwarn!("Panel link boot counter backup write unavailable");
        }
        vision::init_storage();
        link::start(
            pins.link_uart,
            #[cfg(not(feature = "qemu"))]
            pins.vision_uart,
            pins.link_boot,
        )?;
        shell::register_command("link", "status | events", link::command)?;
        shell::register_command(
            "vision",
            "status | mode idle/detect/recog | enroll 1..32 | clear 1..32",
            vision::command,
        )?;
    }
    shell::register_command(
        "io",
        "status | page | mode | brightness | knob | bar | pa1 | config | touch | ir | help",
        |args, out| IO.command(args, out),
    )?;
    shell::register_command(
        "rtc",
        "status | set YYYY-MM-DD HH:MM:SS | alarm HH:MM[:SS] | alarm on/off/clear",
        |args, out| IO.rtc_command(args, out),
    )?;
    shell::register_command(
        "sensors",
        "status|raw|cal|zero|six|cancel|save|auto|dark|light",
        |args, out| SENSORS.command(args, out),
    )?;
    shell::register_command(
        "panel",
        "status | slow | fast | double | on | off | sos | next | prev",
        |args, out| APP.command(args, out),
    )?;
    shell::register_command(
        "stats",
        "Panel inputs, signals, display and sensors",
        |_, out| {
            APP.command("status", out);
            DISPLAY.command("", out);
            SENSORS.command("status", out);
            IO.rtc_command("status", out);
            IO.command("status", out);
            #[cfg(feature = "panel-link")]
            link::command("status", out);
        },
    )?;
    Ok(())
}
