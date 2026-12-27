//! Start Gienah Node as native RTOS tasks or a single SDK polling callback.
use gienah_hal::WifiStationStatus;
use gienah_kernel::{tick_count, KernelError};
#[cfg(feature = "web")]
use gienah_node::web::HttpRuntime;
use gienah_node::{self as node, Interaction, NetworkRuntime};
use gienah_os_core::{cell::SyncCell, device, periodic::PeriodicSchedule};

// Native workers keep a fixed phase. The SDK callback below continues to
// use the host clock and must never block on an RTOS task deadline.
fn periodic(period_ticks: u32, mut step: impl FnMut(u32)) -> ! {
    let mut schedule = PeriodicSchedule::new(period_ticks).expect("IoT task period");
    loop {
        schedule.run_step(&mut step).expect("IoT task context");
    }
}

fn led_task(_arg: *mut ()) {
    let mut interaction = Interaction::new();
    periodic(25, |now| interaction.led(now));
}

fn button_task(_arg: *mut ()) {
    node::initialize_button();
    let mut interaction = Interaction::new();
    periodic(50, |now| interaction.button(now));
}

fn station_status() -> WifiStationStatus {
    device::with_net(|net| {
        net.poll()?;
        Ok(net.station_status())
    })
    .unwrap_or_else(|_| WifiStationStatus::disconnected())
}

#[cfg(feature = "web")]
fn http_task(_arg: *mut ()) {
    let mut server = HttpRuntime::new();
    let heartbeat = service_heartbeat("iot_http");
    periodic(10, |now| {
        if let Some(client) = &heartbeat {
            client.pulse();
        }
        server.poll(now, station_status());
    });
}

fn service_heartbeat(name: &'static str) -> Option<gienah_os_core::watchdog::Client> {
    if gienah_os_core::watchdog::status().enabled {
        Some(
            gienah_os_core::watchdog::subscribe_named(name, 10_000)
                .expect("IoT heartbeat capacity"),
        )
    } else {
        None
    }
}

fn network_task(_arg: *mut ()) {
    let mut network = NetworkRuntime::new();
    let heartbeat = service_heartbeat(if cfg!(feature = "mqtt") {
        "iot_mqtt"
    } else {
        "iot_net"
    });
    loop {
        if let Some(client) = &heartbeat {
            client.pulse();
        }
        network.poll(tick_count(), station_status());
        node::wait_for_work();
    }
}

pub fn spawn_iot_suite() -> Result<(), KernelError> {
    node::init_iot_state();
    #[cfg(feature = "shell")]
    node::register_shell()?;

    let null = core::ptr::null_mut();
    gienah_kernel::spawn("iot_led_fx", 6, 1280, led_task, null)?;
    // Long-press reset traverses A/B configuration, NOR readback and modem
    // disconnect. Size for that path, not just the normal GPIO sample.
    gienah_kernel::spawn("iot_btn_rst", 5, 2048, button_task, null)?;
    #[cfg(feature = "web")]
    gienah_kernel::spawn("iot_http", 4, 3808, http_task, null)?;
    gienah_kernel::spawn(
        if cfg!(feature = "mqtt") {
            "iot_mqtt"
        } else {
            "iot_net"
        },
        4,
        if cfg!(feature = "ota") {
            4608
        } else if cfg!(feature = "mqtt") {
            3072
        } else {
            2304
        },
        network_task,
        null,
    )?;
    Ok(())
}

struct PollingRuntime {
    interaction: Interaction,
    network: NetworkRuntime,
    #[cfg(feature = "web")]
    http: HttpRuntime,
}

impl PollingRuntime {
    const fn new() -> Self {
        Self {
            interaction: Interaction::new(),
            network: NetworkRuntime::new(),
            #[cfg(feature = "web")]
            http: HttpRuntime::new(),
        }
    }
}
static POLLING: SyncCell<PollingRuntime> = SyncCell::new(PollingRuntime::new());

/// Seed board defaults when absent and start the single-threaded SDK runtime.
/// Existing credentials intentionally survive firmware updates.
pub fn init_iot_nonblocking(
    default_ssid: &str,
    default_pass: &str,
    default_mqtt_host: &str,
    default_mqtt_port: u16,
) {
    node::initialize_button();
    #[cfg(feature = "shell")]
    if let Err(err) = node::register_shell() {
        gienah_os_core::kwarn!("[IoT] Shell registration failed: {:?}", err);
    }
    node::config::seed_defaults(
        default_ssid,
        default_pass,
        default_mqtt_host,
        default_mqtt_port,
    );
    node::init_iot_state();
    let _ = POLLING.try_with(|rt| *rt = PollingRuntime::new());
}

/// Advance Gienah Node by one bounded poll on SDK hosts.
/// The board updates the OS clock before invoking this callback.
pub fn poll_iot_nonblocking(now_ms: u32) {
    let _ = POLLING.try_with(|rt| {
        rt.interaction.led(now_ms);
        rt.interaction.button(now_ms);
        let station = station_status();
        #[cfg(feature = "web")]
        rt.http.poll(now_ms, station);
        rt.network.poll(now_ms, station);
    });
}
