//! Firmware task assembly and SDK-hosted polling. Optional services share the
//! same state machines in both modes.

use super::*;
use gienah_hal::{HalError, WifiStationStatus};

#[cfg(feature = "web")]
use super::http_runtime::HttpRuntime;
#[cfg(feature = "mqtt")]
use super::mqtt_runtime::MqttRuntime;
#[cfg(feature = "shell")]
use super::shell_command::cmd_iot;

struct Interaction {
    oled_last_ms: u32,
    btn_since_ms: Option<u32>,
    btn_reset_done: bool,
    btn_reboot_at: Option<u32>,
}

impl Interaction {
    const fn new() -> Self {
        Self {
            oled_last_ms: 0,
            btn_since_ms: None,
            btn_reset_done: false,
            btn_reboot_at: None,
        }
    }

    fn led(&mut self, now: u32) {
        let (mode, visits, mqtt_ok) = with_iot_state(|st| {
            st.led.step(now);
            (st.led.state_name(), st.page_visits, st.mqtt_connected)
        });
        if now.wrapping_sub(self.oled_last_ms) >= 1_000 {
            self.oled_last_ms = now;
            let mut row = FixedStr::<22>::new();
            let _ = write!(
                row,
                "V:{} M:{} L:{}",
                visits,
                if mqtt_ok { "ON" } else { "--" },
                mode
            );
            let _ = device::with_display(|disp| disp.write_text(0, 4, row.as_str()));
        }
    }

    fn button(&mut self, now: u32) {
        if let Some(at) = self.btn_reboot_at {
            if (now.wrapping_sub(at) as i32) >= 0 {
                self.btn_reboot_at = None;
                let _ = device::with_sys_control(|s| s.reboot());
            }
        }
        let low = device::with_gpio_owned(gienah_os_core::resource::Owner::BUTTON, |gpio| {
            gpio.read_pin(FLASH_BUTTON_PIN)
        })
        .map(|high| !high)
        .unwrap_or(false);
        if low {
            if let Some(since) = self.btn_since_ms {
                if !self.btn_reset_done && now.wrapping_sub(since) >= RESET_HOLD_MS {
                    self.btn_reset_done = clear_wifi_credentials().is_ok();
                    if self.btn_reset_done {
                        kwarn!("[WiFi] Cleared stored Wi-Fi credentials. Release FLASH button to reboot.");
                    }
                    // Rate limit retries if storage is temporarily unavailable.
                    self.btn_since_ms = Some(now);
                }
            } else {
                self.btn_since_ms = Some(now);
                self.btn_reset_done = false;
            }
        } else if self.btn_since_ms.take().is_some() && self.btn_reset_done {
            self.btn_reboot_at = Some(now.wrapping_add(150));
        }
    }
}

pub(super) fn clear_wifi_credentials() -> Result<(), HalError> {
    // First commit the durable setting. Flash failure leaves the existing config intact.
    with_iot_state(|st| {
        let mut next = st.config;
        next.set_wifi_credentials("", "");
        st.replace_config(next).map_err(|_| HalError::ProtocolError)
    })?;
    device::with_net(|net| net.clear_wifi_credentials())?;
    with_iot_state(|st| {
        st.restart_mqtt = true;
        #[cfg(feature = "web")]
        {
            st.http_rebind = true;
            st.wifi_phase = provisioning::Phase::Idle;
        }
    });
    wake_network();
    Ok(())
}

fn initialize_button() {
    let _ = device::with_gpio_owned(gienah_os_core::resource::Owner::BUTTON, |g| {
        g.set_pin_mode(FLASH_BUTTON_PIN, PinMode::InputPullUp)
    });
}

fn led_task(_arg: *mut ()) {
    let mut interaction = Interaction::new();
    loop {
        interaction.led(tick_count());
        delay_ms(25);
    }
}

fn button_task(_arg: *mut ()) {
    initialize_button();
    let mut interaction = Interaction::new();
    loop {
        interaction.button(tick_count());
        delay_ms(50);
    }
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
    let heartbeat = service_heartbeat();
    loop {
        if let Some(client) = &heartbeat {
            client.pulse();
        }
        server.poll(tick_count(), station_status());
        delay_ms(10);
    }
}

/// Poll an independent requested/periodic Wi-Fi scan, even with no MQTT
/// broker configured or connected. A SDK driver returns Timeout while its
/// asynchronous scan is pending and the worker polls it until a deadline.
pub(super) fn poll_scan(now: u32, connected: bool, out: &mut dyn Write) -> bool {
    let run = with_iot_state(|st| st.probe.should_run_now(connected, now));
    if !run {
        return false;
    }
    let scan = wifi_probe::try_execute_scan_into_json(out);
    with_iot_state(|st| match scan {
        Ok(found) => {
            st.probe.finish_scan(found as i32, now);
            true
        }
        Err(HalError::Timeout) => false,
        Err(_) => {
            st.probe.finish_scan(-1, now);
            false
        }
    })
}

#[cfg(not(feature = "mqtt"))]
struct Discard;
#[cfg(not(feature = "mqtt"))]
impl Write for Discard {
    fn write_str(&mut self, _: &str) -> core::fmt::Result {
        Ok(())
    }
}

struct NetworkRuntime {
    #[cfg(feature = "mqtt")]
    mqtt: MqttRuntime,
}

impl NetworkRuntime {
    const fn new() -> Self {
        Self {
            #[cfg(feature = "mqtt")]
            mqtt: MqttRuntime::new(),
        }
    }

    fn poll(&mut self, now: u32, station: WifiStationStatus) {
        #[cfg(feature = "web")]
        if provisioning::poll(now, station.connected) {
            return;
        }
        #[cfg(feature = "mqtt")]
        self.mqtt.poll(now, station);

        #[cfg(feature = "ota")]
        {
            let event = with_iot_state(|st| {
                let ev = st.ota.step(now);
                if !st.ota.is_busy() && st.probe.paused_for_ota {
                    st.probe.resume_after_ota(now);
                }
                ev
            });
            #[cfg(feature = "mqtt")]
            self.mqtt.report_ota(&event);
            if let OtaStepEvent::TriggerReboot {
                ota_offset,
                image_size,
            } = event
            {
                let result = device::with_sys_control(|sys| {
                    sys.apply_ota_and_reboot(ota_offset, image_size)
                });
                if result.is_err() {
                    let failure = with_iot_state(|st| st.ota.reboot_failed());
                    #[cfg(feature = "mqtt")]
                    self.mqtt.report_ota(&failure);
                    #[cfg(not(feature = "mqtt"))]
                    let _ = failure;
                    kwarn!("[OTA] Boot handoff failed");
                }
                return;
            }
        }

        #[cfg(feature = "mqtt")]
        self.mqtt.poll_scan(now, station.connected);
        #[cfg(not(feature = "mqtt"))]
        poll_scan(now, station.connected, &mut Discard);
    }
}

fn service_heartbeat() -> Option<gienah_os_core::watchdog::Client> {
    if gienah_os_core::watchdog::status().enabled {
        Some(gienah_os_core::watchdog::subscribe(10_000).expect("IoT heartbeat capacity"))
    } else {
        None
    }
}

fn network_task(_arg: *mut ()) {
    let mut network = NetworkRuntime::new();
    let heartbeat = service_heartbeat();
    loop {
        if let Some(client) = &heartbeat {
            client.pulse();
        }
        network.poll(tick_count(), station_status());
        let busy = with_iot_state(|st| {
            st.ota_busy() || st.probe.scanning_requested || st.probe.scan_in_progress()
        });
        let _ = IOT_EVENTS.wait_bits(
            EVT_NETWORK_WAKE,
            EventWaitMode::Any,
            true,
            Timeout::from_ms(if busy { 10 } else { 25 }),
        );
    }
}

pub fn spawn_iot_suite() -> Result<(), KernelError> {
    init_iot_state();
    #[cfg(feature = "shell")]
    shell::register_command(
        "iot",
        "Control IoT-node services (status/wifi/mqtt/led/scan/selftest)",
        cmd_iot,
    )?;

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
    initialize_button();
    #[cfg(feature = "shell")]
    let _ = shell::register_command(
        "iot",
        "Control IoT-node services (status/wifi/mqtt/led/scan/selftest)",
        cmd_iot,
    );
    if let Ok(mut cfg) = load_or_init_config() {
        let mut dirty = false;
        if config::valid_wifi_credentials(default_ssid, default_pass)
            && cfg.wifi_ssid_str().is_empty()
        {
            cfg.set_wifi_credentials(default_ssid, default_pass);
            dirty = true;
        }
        #[cfg(feature = "mqtt")]
        if !default_mqtt_host.is_empty() && cfg.mqtt_host_str().is_empty() {
            cfg.set_mqtt_host(default_mqtt_host);
            cfg.mqtt_port = if default_mqtt_port == 0 {
                1883
            } else {
                default_mqtt_port
            };
            dirty = true;
        }
        #[cfg(not(feature = "mqtt"))]
        let _ = (default_mqtt_host, default_mqtt_port);
        if dirty && save_config(&mut cfg).is_err() {
            kwarn!("[IoT] Board defaults could not be persisted");
        }
    }

    init_iot_state();
    let _ = POLLING.try_with(|rt| *rt = PollingRuntime::new());
}

/// Advance the selected firmware services by one bounded poll on SDK hosts.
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
