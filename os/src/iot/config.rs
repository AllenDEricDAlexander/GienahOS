//! Device Constants, Salted Password Auth & Dual-Sector Wear-Leveled Flash Config (`app_config.h`).

use crate::device;
use crate::iot::crypto::{constant_time_eq_32, derive_password, fnv32};

pub const DEVICE_ID: &str = "esp8266-001";
pub const TARGET_MODEL: &str = "NodeMCU-ESP8266-12E";
pub const FIRMWARE_VERSION: &str = "2.0.0-gienah";
pub const FIRMWARE_TAG: &str = "GIENAH-RUST-IOT";
pub const BUILD_TIME: &str = "2026-12-24 Rust/GienahOS";

pub const TOPIC_VISITS: &str = "iot/devices/esp8266-001/visits";
pub const TOPIC_STATUS: &str = "iot/devices/esp8266-001/status";
pub const TOPIC_COMMANDS: &str = "iot/devices/esp8266-001/commands";
pub const TOPIC_ACK: &str = "iot/devices/esp8266-001/ack";
pub const TOPIC_OTA_PROGRESS: &str = "iot/devices/esp8266-001/ota/progress";
pub const TOPIC_WIFI_SCAN: &str = "iot/devices/esp8266-001/wifi-scan";
pub const TOPIC_DIAGNOSTICS: &str = "iot/devices/esp8266-001/diagnostics";
pub const TOPIC_EVENTS: &str = "iot/devices/esp8266-001/events";

pub const SETUP_AP: &str = "ESP8266-IoT-Setup";
pub const SETUP_AP_PASSWORD: &str = "esp82661234";
pub const ADMIN_USER: &str = "admin";
pub const DEFAULT_PASSWORD: &str = "123456";

pub const FLASH_BUTTON_PIN: u8 = 0; // GPIO0 / NodeMCU FLASH button
pub const BOARD_LED_PIN: u8 = 2;    // GPIO2 / NodeMCU active-low blue LED
pub const RESET_HOLD_MS: u32 = 5_000;
pub const MQTT_RETRY_MS: u32 = 5_000;
pub const MQTT_SYNC_MS: u32 = 30_000;
pub const SESSION_LIFETIME_MS: u32 = 3_600_000;
pub const LOGIN_LOCK_MS: u32 = 60_000;

pub const CONFIG_MAGIC: u32 = 0x8266_ABCD;
pub const CONFIG_VERSION: u16 = 1;
pub const CONFIG_RECORD_LEN: usize = 180;

/// Persistent device configuration stored atomically across A/B SPI Flash sectors.
#[derive(Clone, Copy)]
pub struct DeviceConfig {
    pub magic: u32,
    pub version: u16,
    pub mqtt_port: u16,
    pub seq: u32,
    pub mqtt_host: [u8; 16],
    pub wifi_ssid: [u8; 33],
    pub wifi_pass: [u8; 65],
    pub salt: [u8; 16],
    pub password_digest: [u8; 32],
    pub password_changed: u8,
    pub active_sector_b: bool,
}

impl DeviceConfig {
    pub const fn empty() -> Self {
        Self {
            magic: 0,
            version: 0,
            mqtt_port: 1883,
            seq: 0,
            mqtt_host: [0; 16],
            wifi_ssid: [0; 33],
            wifi_pass: [0; 65],
            salt: [0; 16],
            password_digest: [0; 32],
            password_changed: 0,
            active_sector_b: false,
        }
    }

    pub fn mqtt_host_str(&self) -> &str {
        nul_terminated_str(&self.mqtt_host)
    }

    pub fn set_mqtt_host(&mut self, host: &str) {
        write_nul_padded(&mut self.mqtt_host, host);
    }

    pub fn wifi_ssid_str(&self) -> &str {
        nul_terminated_str(&self.wifi_ssid)
    }

    pub fn wifi_pass_str(&self) -> &str {
        nul_terminated_str(&self.wifi_pass)
    }

    pub fn set_wifi_credentials(&mut self, ssid: &str, pass: &str) {
        write_nul_padded(&mut self.wifi_ssid, ssid);
        write_nul_padded(&mut self.wifi_pass, pass);
    }

    pub fn verify_password(&self, attempted: &str) -> bool {
        let computed = derive_password(attempted.as_bytes(), &self.salt);
        constant_time_eq_32(&computed, &self.password_digest)
    }

    pub fn set_new_password(&mut self, new_pass: &str, new_salt: [u8; 16]) {
        self.salt = new_salt;
        self.password_digest = derive_password(new_pass.as_bytes(), &self.salt);
        self.password_changed = 1;
    }

    pub fn to_record_bytes(&self) -> [u8; CONFIG_RECORD_LEN] {
        let mut out = [0u8; CONFIG_RECORD_LEN];
        out[0..4].copy_from_slice(&CONFIG_MAGIC.to_le_bytes());
        out[4..6].copy_from_slice(&CONFIG_VERSION.to_le_bytes());
        out[6..8].copy_from_slice(&self.mqtt_port.to_le_bytes());
        out[8..12].copy_from_slice(&self.seq.to_le_bytes());
        out[12..28].copy_from_slice(&self.mqtt_host);
        out[28..61].copy_from_slice(&self.wifi_ssid);
        out[61..126].copy_from_slice(&self.wifi_pass);
        out[126..142].copy_from_slice(&self.salt);
        out[142..174].copy_from_slice(&self.password_digest);
        out[174] = self.password_changed;
        out[175] = 0;
        let csum = fnv32(&out[..176]);
        out[176..180].copy_from_slice(&csum.to_le_bytes());
        out
    }

    pub fn from_record_bytes(raw: &[u8; CONFIG_RECORD_LEN], from_sector_b: bool) -> Option<Self> {
        let magic = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let version = u16::from_le_bytes([raw[4], raw[5]]);
        let mqtt_port = u16::from_le_bytes([raw[6], raw[7]]);
        let seq = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let password_changed = raw[174];
        let stored_csum = u32::from_le_bytes([raw[176], raw[177], raw[178], raw[179]]);

        if magic != CONFIG_MAGIC
            || version != CONFIG_VERSION
            || mqtt_port == 0
            || raw[27] != 0
            || raw[60] != 0
            || raw[125] != 0
            || password_changed > 1
            || stored_csum != fnv32(&raw[..176])
        {
            return None;
        }

        let mut cfg = Self::empty();
        cfg.magic = magic;
        cfg.version = version;
        cfg.mqtt_port = mqtt_port;
        cfg.seq = seq;
        cfg.mqtt_host.copy_from_slice(&raw[12..28]);
        cfg.wifi_ssid.copy_from_slice(&raw[28..61]);
        cfg.wifi_pass.copy_from_slice(&raw[61..126]);
        cfg.salt.copy_from_slice(&raw[126..142]);
        cfg.password_digest.copy_from_slice(&raw[142..174]);
        cfg.password_changed = password_changed;
        cfg.active_sector_b = from_sector_b;
        Some(cfg)
    }
}

#[inline]
fn nul_terminated_str(buf: &[u8]) -> &str {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    core::str::from_utf8(&buf[..end]).unwrap_or("")
}

#[inline]
fn write_nul_padded(dst: &mut [u8], s: &str) {
    dst.fill(0);
    let b = s.as_bytes();
    let max_n = dst.len().saturating_sub(1).min(b.len());
    dst[..max_n].copy_from_slice(&b[..max_n]);
}

pub fn random_salt_16() -> [u8; 16] {
    let mut salt = [0u8; 16];
    for chunk in salt.chunks_exact_mut(4) {
        let r = device::with_sys_control(|s| Ok(s.random_u32()))
            .unwrap_or_else(|_| 0xA5A5_5A5A ^ gienah_kernel::tick_count());
        chunk.copy_from_slice(&r.to_le_bytes());
    }
    salt
}

/// Load existing `DeviceConfig` from A/B SPI Flash sectors or initialize default `admin` / `123456`
/// on blank (`0xFF`) Flash. Never auto-resets password if non-blank Flash is corrupted!
#[inline(never)]
pub fn load_or_init_config() -> Result<DeviceConfig, ()> {
    let mut raw_a = [0xFFu8; CONFIG_RECORD_LEN];
    let mut raw_b = [0xFFu8; CONFIG_RECORD_LEN];
    let has_flash = device::with_flash(|fl| {
        let (off_a, off_b) = fl.config_sector_offsets();
        fl.read(off_a, &mut raw_a)?;
        fl.read(off_b, &mut raw_b)?;
        Ok(())
    })
    .is_ok();

    if !has_flash {
        // Fallback RAM-only initialization when no FlashStorage is mounted
        let mut fresh = DeviceConfig::empty();
        fresh.magic = CONFIG_MAGIC;
        fresh.version = CONFIG_VERSION;
        fresh.mqtt_port = 1883;
        fresh.seq = 1;
        fresh.salt = random_salt_16();
        fresh.password_digest = derive_password(DEFAULT_PASSWORD.as_bytes(), &fresh.salt);
        fresh.password_changed = 0;
        return Ok(fresh);
    }

    let blank_a = raw_a.iter().all(|&b| b == 0xFF);
    let blank_b = raw_b.iter().all(|&b| b == 0xFF);
    let valid_a = DeviceConfig::from_record_bytes(&raw_a, false);
    let valid_b = DeviceConfig::from_record_bytes(&raw_b, true);

    match (valid_a, valid_b) {
        (Some(a), Some(b)) => {
            if (b.seq.wrapping_sub(a.seq) as i32) > 0 {
                Ok(b)
            } else {
                Ok(a)
            }
        }
        (Some(a), None) => Ok(a),
        (None, Some(b)) => Ok(b),
        (None, None) if blank_a && blank_b => {
            let mut fresh = DeviceConfig::empty();
            fresh.magic = CONFIG_MAGIC;
            fresh.version = CONFIG_VERSION;
            fresh.mqtt_port = 1883;
            fresh.seq = 0;
            fresh.salt = random_salt_16();
            fresh.password_digest = derive_password(DEFAULT_PASSWORD.as_bytes(), &fresh.salt);
            fresh.password_changed = 0;
            fresh.active_sector_b = true; // First save will write to Sector A!
            save_config(&mut fresh)?;
            Ok(fresh)
        }
        (None, None) => {
            // Corrupted non-blank config sectors: refuse to reset admin password!
            Err(())
        }
    }
}

/// Atomically persist `cfg` into the inactive ping-pong Flash sector and verify readback checksum.
#[inline(never)]
pub fn save_config(cfg: &mut DeviceConfig) -> Result<(), ()> {
    cfg.magic = CONFIG_MAGIC;
    cfg.version = CONFIG_VERSION;
    cfg.seq = cfg.seq.wrapping_add(1);
    let write_to_b = !cfg.active_sector_b;
    let rec = cfg.to_record_bytes();

    let flash_res = device::with_flash(|fl| {
        let (off_a, off_b) = fl.config_sector_offsets();
        let target_off = if write_to_b { off_b } else { off_a };
        fl.erase_sector(target_off)?;
        fl.write(target_off, &rec)?;
        let mut verify = [0u8; CONFIG_RECORD_LEN];
        fl.read(target_off, &mut verify)?;
        if verify != rec {
            return Err(gienah_hal::HalError::ProtocolError);
        }
        Ok(())
    });

    match flash_res {
        Ok(()) => {
            cfg.active_sector_b = write_to_b;
            Ok(())
        }
        Err(gienah_hal::HalError::NotAttached) => Ok(()),
        Err(_) => Err(()),
    }
}
