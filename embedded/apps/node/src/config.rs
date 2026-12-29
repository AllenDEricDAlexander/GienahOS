//! Device identity and the stable, dual-sector Flash settings record.

use gienah_os_core::{device, kwarn};
use gienah_service::crypto::{constant_time_eq_32, derive_password, fnv32};

pub const DEVICE_ID: &str = env!("GIENAH_NODE_DEVICE_ID");
pub const TARGET_MODEL: &str = "NodeMCU-ESP8266-12E";
pub const FIRMWARE_VERSION: &str = match option_env!("GIENAH_FIRMWARE_VERSION") {
    Some(v) => v,
    None => "2.0.0-gienah",
};
pub const FIRMWARE_TAG: &str = "GIENAH-RUST-IOT";
pub const BUILD_TIME: &str = "2026-12-24 Rust/GienahOS";

pub const SETUP_AP: &str = "ESP8266-IoT-Setup";
pub const SETUP_AP_PASSWORD: &str = "esp82661234";
pub const ADMIN_USER: &str = "admin";
pub const DEFAULT_PASSWORD: &str = "123456";

pub const FLASH_BUTTON_PIN: u8 = 0; // GPIO0 / NodeMCU FLASH button
pub const BOARD_LED_PIN: u8 = 2; // GPIO2 / NodeMCU active-low blue LED
pub const RESET_HOLD_MS: u32 = 5_000;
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

/// The fixed-width record stores UTF-8 with a trailing NUL. ESP-AT accepts
/// quoted fields, so reject delimiters on the external modem path.
pub fn valid_wifi_credentials(ssid: &str, password: &str) -> bool {
    let valid_password = match password.len() {
        0 => true,
        8..=63 => password.bytes().all(|c| (0x20..=0x7e).contains(&c)),
        64 => password.bytes().all(|c| c.is_ascii_hexdigit()),
        _ => false,
    };
    !ssid.is_empty()
        && ssid.len() <= 32
        && !ssid.chars().any(char::is_control)
        && valid_password
        && [ssid, password].iter().all(|text| {
            text.bytes().all(|byte| {
                !byte.is_ascii_control()
                    && (cfg!(feature = "sdk-hosted") || !matches!(byte, b'"' | b'\\' | b','))
            })
        })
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

    /// Validate the fixed on-flash format without constructing a full config on the stack.
    fn record_seq(raw: &[u8; CONFIG_RECORD_LEN]) -> Option<u32> {
        let magic = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let version = u16::from_le_bytes([raw[4], raw[5]]);
        let mqtt_port = u16::from_le_bytes([raw[6], raw[7]]);
        let seq = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let stored_csum = u32::from_le_bytes([raw[176], raw[177], raw[178], raw[179]]);
        if magic != CONFIG_MAGIC
            || version != CONFIG_VERSION
            || mqtt_port == 0
            || raw[27] != 0
            || raw[60] != 0
            || raw[125] != 0
            || raw[174] > 1
            || stored_csum != fnv32(&raw[..176])
        {
            return None;
        }
        Some(seq)
    }

    #[inline(never)]
    pub fn from_record_bytes(raw: &[u8; CONFIG_RECORD_LEN], from_sector_b: bool) -> Option<Self> {
        let seq = Self::record_seq(raw)?;
        let mqtt_port = u16::from_le_bytes([raw[6], raw[7]]);
        let mut cfg = Self::empty();
        cfg.magic = CONFIG_MAGIC;
        cfg.version = CONFIG_VERSION;
        cfg.mqtt_port = mqtt_port;
        cfg.seq = seq;
        cfg.mqtt_host.copy_from_slice(&raw[12..28]);
        cfg.wifi_ssid.copy_from_slice(&raw[28..61]);
        cfg.wifi_pass.copy_from_slice(&raw[61..126]);
        cfg.salt.copy_from_slice(&raw[126..142]);
        cfg.password_digest.copy_from_slice(&raw[142..174]);
        cfg.password_changed = raw[174];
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

pub fn try_random_salt_16() -> Result<[u8; 16], ()> {
    device::with_sys_control(|sys| {
        let mut salt = [0u8; 16];
        for chunk in salt.chunks_exact_mut(4) {
            chunk.copy_from_slice(&sys.random_u32().to_le_bytes());
        }
        Ok(salt)
    })
    .map_err(|_| ())
}

/// Hardware RNG must be configured by the board. Call `try_random_salt_16`
/// when its availability is uncertain.
pub fn random_salt_16() -> [u8; 16] {
    try_random_salt_16().expect("hardware RNG unavailable")
}

/// Load existing `DeviceConfig` from A/B SPI Flash sectors or initialize default `admin` / `123456`
/// on blank (`0xFF`) Flash. Never auto-resets password if non-blank Flash is corrupted!
#[inline(never)]
pub fn load_or_init_config() -> Result<DeviceConfig, ()> {
    let mut raw_a = [0xFFu8; CONFIG_RECORD_LEN];
    let mut raw_b = [0xFFu8; CONFIG_RECORD_LEN];
    let (read_a, read_b) = gienah_os_core::storage::with_config_flash(|fl| {
        let (off_a, off_b) = fl.config_sector_offsets();
        let a = fl.read(off_a, &mut raw_a).is_ok();
        let b = fl.read(off_b, &mut raw_b).is_ok();
        Ok((a, b))
    })
    .map_err(|_| ())?;

    let blank_a = read_a && raw_a.iter().all(|&b| b == 0xFF);
    let blank_b = read_b && raw_b.iter().all(|&b| b == 0xFF);
    let seq_a = if read_a {
        DeviceConfig::record_seq(&raw_a)
    } else {
        None
    };
    let seq_b = if read_b {
        DeviceConfig::record_seq(&raw_b)
    } else {
        None
    };
    let use_b = match (seq_a, seq_b) {
        (Some(a), Some(b)) => (b.wrapping_sub(a) as i32) > 0,
        (Some(_), None) => false,
        (None, Some(_)) => true,
        (None, None) if blank_a && blank_b => return initialize_config(),
        (None, None) => return Err(()),
    };
    DeviceConfig::from_record_bytes(if use_b { &raw_b } else { &raw_a }, use_b).ok_or(())
}

#[inline(never)]
fn initialize_config() -> Result<DeviceConfig, ()> {
    let mut fresh = DeviceConfig::empty();
    fresh.magic = CONFIG_MAGIC;
    fresh.version = CONFIG_VERSION;
    fresh.salt = try_random_salt_16()?;
    fresh.password_digest = derive_password(DEFAULT_PASSWORD.as_bytes(), &fresh.salt);
    fresh.active_sector_b = true; // First save will write to Sector A.
    save_config(&mut fresh)?;
    Ok(fresh)
}

/// Atomically persist `cfg` into the inactive ping-pong Flash sector and verify readback checksum.
#[inline(never)]
pub fn save_config(cfg: &mut DeviceConfig) -> Result<(), ()> {
    let next_seq = cfg.seq.wrapping_add(1);
    let write_to_b = !cfg.active_sector_b;
    let mut rec = cfg.to_record_bytes();
    rec[8..12].copy_from_slice(&next_seq.to_le_bytes());
    let checksum = fnv32(&rec[..176]);
    rec[176..180].copy_from_slice(&checksum.to_le_bytes());

    gienah_os_core::storage::with_config_flash(|fl| {
        let (off_a, off_b) = fl.config_sector_offsets();
        let target_off = if write_to_b { off_b } else { off_a };
        fl.erase_sector(target_off)?;
        fl.write(target_off, &rec)?;
        let mut verify = [0u8; 60];
        for (index, part) in rec.chunks(verify.len()).enumerate() {
            fl.read(
                target_off + (index * verify.len()) as u32,
                &mut verify[..part.len()],
            )?;
            if &verify[..part.len()] != part {
                return Err(gienah_hal::HalError::ProtocolError);
            }
        }
        Ok(())
    })
    .map_err(|_| ())?;

    cfg.magic = CONFIG_MAGIC;
    cfg.version = CONFIG_VERSION;
    cfg.seq = next_seq;
    cfg.active_sector_b = write_to_b;
    Ok(())
}

/// Seed or refresh explicit board defaults, preserving settings when defaults are empty.
pub fn seed_defaults(
    default_ssid: &str,
    default_pass: &str,
    default_mqtt_host: &str,
    default_mqtt_port: u16,
) {
    if let Ok(mut cfg) = load_or_init_config() {
        let mut dirty = false;
        if valid_wifi_credentials(default_ssid, default_pass)
            && (cfg.wifi_ssid_str() != default_ssid || cfg.wifi_pass_str() != default_pass)
        {
            cfg.set_wifi_credentials(default_ssid, default_pass);
            dirty = true;
        }
        #[cfg(feature = "mqtt")]
        if !default_mqtt_host.is_empty() {
            let port = if default_mqtt_port == 0 {
                1883
            } else {
                default_mqtt_port
            };
            if cfg.mqtt_host_str() != default_mqtt_host || cfg.mqtt_port != port {
                cfg.set_mqtt_host(default_mqtt_host);
                cfg.mqtt_port = port;
                dirty = true;
            }
        }
        #[cfg(not(feature = "mqtt"))]
        let _ = (default_mqtt_host, default_mqtt_port);
        if dirty && save_config(&mut cfg).is_err() {
            kwarn!("[IoT] Board defaults could not be persisted");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // The v1 record is shared by every service configuration. A build without
    // Web or MQTT must preserve their fields while changing device settings.
    #[test]
    fn version_one_record_round_trips_across_service_selections() {
        let mut v1 = [0u8; 180];
        v1[..12].copy_from_slice(&[0xcd, 0xab, 0x66, 0x82, 1, 0, 0x5c, 7, 17, 0, 0, 0]);
        v1[12..22].copy_from_slice(b"192.0.2.10");
        v1[28..31].copy_from_slice(b"Lab");
        v1[61..69].copy_from_slice(b"test-psk");
        v1[126..142].fill(0x22);
        v1[142..174].fill(0x33);
        v1[174] = 1;
        v1[176..].copy_from_slice(&0x4752be2cu32.to_le_bytes());
        let mut cfg = DeviceConfig::from_record_bytes(&v1, true).unwrap();
        assert_eq!(cfg.mqtt_host_str(), "192.0.2.10");
        assert_eq!(cfg.mqtt_port, 1884);
        assert_eq!(cfg.wifi_ssid_str(), "Lab");
        assert_eq!(cfg.to_record_bytes(), v1);
        cfg.set_wifi_credentials("Office", "");
        let updated = cfg.to_record_bytes();
        assert_eq!(&updated[..28], &v1[..28]);
        assert_eq!(&updated[126..176], &v1[126..176]);
        assert!(DeviceConfig::from_record_bytes(&updated, false).is_some());
    }

    #[test]
    fn wifi_form_accepts_exact_byte_bounds_without_truncation() {
        assert!(valid_wifi_credentials("设备 1", ""));
        assert!(valid_wifi_credentials(
            "12345678901234567890123456789012",
            "12345678"
        ));
        assert!(valid_wifi_credentials(
            "A",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        ));
        assert!(!valid_wifi_credentials(
            "123456789012345678901234567890123",
            ""
        ));
        assert!(!valid_wifi_credentials("abc\0", "password"));
        assert!(!valid_wifi_credentials("bad\r\n", ""));
        assert!(!valid_wifi_credentials("ssid", "1234567"));
        assert!(!valid_wifi_credentials(
            "ssid",
            "z123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        ));
    }
}
