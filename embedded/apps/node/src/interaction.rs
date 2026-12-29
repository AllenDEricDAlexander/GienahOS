//! Local LED, OLED and long-press reset behavior.
use super::config::{FLASH_BUTTON_PIN, RESET_HOLD_MS};
#[cfg(feature = "web")]
use super::provisioning;
use super::{wake_network, with_iot_state};
use core::fmt::Write;
use gienah_hal::{HalError, PinMode};
use gienah_os_core::{device, kwarn};
use gienah_service::json::FixedStr;

pub struct Interaction {
    oled_last_ms: u32,
    btn_since_ms: Option<u32>,
    btn_reset_done: bool,
    btn_reboot_at: Option<u32>,
}

impl Interaction {
    pub const fn new() -> Self {
        Self {
            oled_last_ms: 0,
            btn_since_ms: None,
            btn_reset_done: false,
            btn_reboot_at: None,
        }
    }

    pub fn led(&mut self, now: u32) {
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

    pub fn button(&mut self, now: u32) {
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

pub fn initialize_button() {
    let _ = device::with_gpio_owned(gienah_os_core::resource::Owner::BUTTON, |g| {
        g.set_pin_mode(FLASH_BUTTON_PIN, PinMode::InputPullUp)
    });
}

impl Default for Interaction {
    fn default() -> Self {
        Self::new()
    }
}
