//! GienahOS Onboard 2.4 GHz Wi-Fi Firmware for **ESP8266 NodeMCU (`ESP-12F`)**.
//!
//! Runs 100% of GienahOS's pure-Rust OS & IoT services (`gienah-os::iot` Web Console `:80`,
//! MQTT 3.1.1 client `:1883`, 4096-round Salted SHA-256, A/B Dual-Sector SPI Flash `DeviceConfig`,
//! 6-mode Sigma-Delta PWM `LedFx`, `GPIO0` 5s reset button, `DeviceRegistry`, and interactive
//! `115200 8N1` UART `gienah>` Shell) on top of the ESP8266's **internal 2.4 GHz Wi-Fi transceiver**
//! via [`OnboardWifiNetStack`] (`impl gienah_hal::NetStack`).
//! The optional panel-link profile assigns UART0 to GPIO13/15 and gives the
//! operating system a RAM-only console.

#![no_std]
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch))]

#[cfg(all(feature = "panel-link", feature = "shell"))]
compile_error!("The panel-link profile needs exclusive use of UART0 (disable shell)");

#[cfg(feature = "panel-link")]
mod panel_uart;

use core::cell::UnsafeCell;
#[cfg(feature = "shell")]
use core::fmt::Write;
use core::mem::MaybeUninit;
use core::panic::PanicInfo;
use gienah_os::resource::{reserve_pin, Owner};

use esp8266_hal::flash::{
    eboot_crc32, is_writable_range as is_writable_flash_range, CONFIG_SECTOR_A, CONFIG_SECTOR_B,
    FILE_SECTORS, FLASH_SECTOR_BYTES, FLASH_TOTAL_BYTES, OTA_SLOT1_CAPACITY, OTA_SLOT1_OFFSET,
};
use esp8266_hal::{
    ChipInfo, Esp8266Adc, Esp8266GpioBank, Esp8266OpenDrainPin, Esp8266Pwm, GpioPin,
};
#[cfg(not(feature = "panel-link"))]
use esp8266_hal::Uart0;
use gienah_hal::{
    FlashStorage, HalError, NetStack, SocketId, SoftI2c, SystemControl, WifiApInfo, WifiEncryption,
    WifiStationStatus,
};
#[cfg(feature = "ext-oled")]
use gienah_os::drivers::Ssd1306SharedI2c;
#[cfg(feature = "iot-base")]
use gienah_os::iot;
use gienah_os::prelude::SystemHeapProxy;
#[cfg(feature = "shell")]
use gienah_os::shell;
use gienah_os::{console, device, kinfo};

pub const BOARD_LED_PIN: u8 = 2; // NodeMCU D4 / ESP-12F Blue LED (active-low)
pub const I2C_SDA_PIN: u8 = 4; // NodeMCU D2
pub const I2C_SCL_PIN: u8 = 5; // NodeMCU D1
pub const CPU_HZ: u32 = 160_000_000;
pub const UART_APB_HZ: u32 = 80_000_000;
pub const CONSOLE_BAUD: u32 = 115_200;

#[global_allocator]
static ALLOCATOR: SystemHeapProxy = SystemHeapProxy;

#[repr(C)]
struct CStationInfo {
    connected: u8,
    ip: [u8; 4],
    ssid: [u8; 32],
    ssid_len: u8,
    rssi: i8,
    channel: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CScanApItem {
    ssid: [u8; 32],
    ssid_len: u8,
    bssid: [u8; 6],
    rssi: i8,
    channel: u8,
    authmode: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CRelayInfo {
    relay_enabled: u8,
    ap_active: u8,
    napt_active: u8,
    connected_stations: u8,
    dhcp_leases: u8,
    ap_ip: [u8; 4],
    dns_ip: [u8; 4],
    ap_ssid: [u8; 32],
    ap_ssid_len: u8,
}

extern "C" {
    fn gienah_sdk_wifi_status(out: *mut CStationInfo);
    fn gienah_sdk_wifi_connect(
        ssid_ptr: *const u8,
        ssid_len: usize,
        pass_ptr: *const u8,
        pass_len: usize,
    ) -> i32;
    fn gienah_sdk_wifi_start_ap(
        ssid_ptr: *const u8,
        ssid_len: usize,
        pass_ptr: *const u8,
        pass_len: usize,
    ) -> i32;
    fn gienah_sdk_wifi_clear() -> i32;
    fn gienah_sdk_wifi_disconnect() -> i32;
    #[cfg(any(feature = "shell", feature = "panel-link"))]
    fn gienah_sdk_wifi_set_relay(enabled: u8) -> i32;
    #[cfg(feature = "shell")]
    fn gienah_sdk_wifi_set_relay_ap(
        ssid_ptr: *const u8,
        ssid_len: usize,
        pass_ptr: *const u8,
        pass_len: usize,
    ) -> i32;
    fn gienah_sdk_wifi_relay_status(out: *mut CRelayInfo);
    fn gienah_sdk_wifi_scan(max_items: usize, out_total: *mut usize) -> usize;
    fn gienah_sdk_scan_item(index: usize, out: *mut CScanApItem) -> i32;

    fn gienah_sdk_tcp_listen(port: u16) -> i32;
    fn gienah_sdk_tcp_accept() -> i32;
    fn gienah_sdk_tcp_connect(ip4: *const u8, port: u16) -> i32;
    fn gienah_sdk_tcp_is_connected(sock: u8) -> i32;
    fn gienah_sdk_tcp_connection_status(sock: u8) -> i32;
    fn gienah_sdk_tcp_send(sock: u8, data: *const u8, len: usize) -> i32;
    fn gienah_sdk_tcp_recv(sock: u8, buf: *mut u8, max_len: usize) -> i32;
    fn gienah_sdk_tcp_close(sock: u8) -> i32;
    fn gienah_sdk_tcp_abort(sock: u8) -> i32;

    fn gienah_sdk_flash_read(addr: u32, dst: *mut u32, size: u32) -> i32;
    fn gienah_sdk_flash_write(addr: u32, src: *const u32, size: u32) -> i32;
    fn gienah_sdk_flash_erase_sector(sec: u16) -> i32;

    fn gienah_sdk_random_u32() -> u32;
    fn gienah_sdk_reset_reason() -> u32;
    fn gienah_sdk_reboot() -> !;
    fn gienah_sdk_rtc_write(words32: *const u32, count: usize) -> i32;
    fn gienah_sdk_free_heap() -> u32;
    fn gienah_sdk_heap_stats(stats: *mut gienah_hal::PlatformHeap);
}

// ============================================================================
// Pluggable `NetStack` Driver Over Onboard ESP8266 2.4 GHz Radio & lwIP2
// ============================================================================

pub struct OnboardWifiNetStack;

impl OnboardWifiNetStack {
    pub const fn new() -> Self {
        Self
    }
}

fn map_sdk_authmode(auth: u8) -> WifiEncryption {
    match auth {
        0 => WifiEncryption::Open,
        1 => WifiEncryption::Wep,
        2 => WifiEncryption::WpaPsk,
        3 => WifiEncryption::Wpa2Psk,
        4 => WifiEncryption::WpaWpa2Psk,
        _ => WifiEncryption::Unknown,
    }
}

impl NetStack for OnboardWifiNetStack {
    fn driver_name(&self) -> &'static str {
        "esp8266-onboard-wifi(lwip2)"
    }

    fn probe(&mut self) -> bool {
        true
    }

    fn poll(&mut self) -> Result<(), HalError> {
        Ok(())
    }

    fn station_status(&self) -> WifiStationStatus {
        let mut raw = CStationInfo {
            connected: 0,
            ip: [0; 4],
            ssid: [0; 32],
            ssid_len: 0,
            rssi: -100,
            channel: 0,
        };
        unsafe {
            gienah_sdk_wifi_status(&mut raw);
        }
        WifiStationStatus {
            connected: raw.connected != 0,
            ip: raw.ip,
            ssid: raw.ssid,
            ssid_len: raw.ssid_len.min(32),
            rssi: raw.rssi,
            channel: raw.channel,
        }
    }

    fn connect_ap(&mut self, ssid: &str, password: &str) -> Result<[u8; 4], HalError> {
        let rc = unsafe {
            gienah_sdk_wifi_connect(ssid.as_ptr(), ssid.len(), password.as_ptr(), password.len())
        };
        if rc == 0 {
            Ok(self.station_status().ip)
        } else {
            Err(HalError::ProtocolError)
        }
    }

    fn start_config_portal(
        &mut self,
        ap_ssid: &str,
        ap_password: &str,
    ) -> Result<[u8; 4], HalError> {
        let rc = unsafe {
            gienah_sdk_wifi_start_ap(
                ap_ssid.as_ptr(),
                ap_ssid.len(),
                ap_password.as_ptr(),
                ap_password.len(),
            )
        };
        if rc == 0 {
            Ok([192, 168, 4, 1])
        } else {
            Err(HalError::ProtocolError)
        }
    }

    fn disconnect_ap(&mut self) -> Result<(), HalError> {
        if unsafe { gienah_sdk_wifi_disconnect() } == 0 {
            Ok(())
        } else {
            Err(HalError::ProtocolError)
        }
    }

    fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
        if unsafe { gienah_sdk_wifi_clear() } == 0 {
            Ok(())
        } else {
            Err(HalError::ProtocolError)
        }
    }

    fn scan_networks(&mut self, out: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
        let mut total_found = 0usize;
        let max_n = out.len();
        let stored = unsafe { gienah_sdk_wifi_scan(max_n, &mut total_found) };
        if stored == usize::MAX {
            return Err(HalError::Timeout);
        }
        if stored > max_n {
            return Err(HalError::ProtocolError);
        }

        for (index, ap) in out.iter_mut().take(stored).enumerate() {
            // Keep only one AP on the callback stack. The SDK owns the list.
            let mut item = MaybeUninit::uninit();
            if unsafe { gienah_sdk_scan_item(index, item.as_mut_ptr()) } != 0 {
                return Err(HalError::ProtocolError);
            }
            let r = unsafe { item.assume_init() };
            let sl = (r.ssid_len as usize).min(32);
            let ssid_s = core::str::from_utf8(&r.ssid[..sl]).unwrap_or("");
            let mut bssid_str = [0u8; 17];
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            for (bi, &b) in r.bssid.iter().enumerate() {
                bssid_str[bi * 3] = HEX[(b >> 4) as usize];
                bssid_str[bi * 3 + 1] = HEX[(b & 0xF) as usize];
                if bi < 5 {
                    bssid_str[bi * 3 + 2] = b':';
                }
            }
            let bs = core::str::from_utf8(&bssid_str).unwrap_or("00:00:00:00:00:00");
            *ap =
                WifiApInfo::from_parts(ssid_s, bs, r.rssi, r.channel, map_sdk_authmode(r.authmode));
        }
        Ok((stored, total_found.max(stored)))
    }

    fn tcp_listen(&mut self, port: u16) -> Result<(), HalError> {
        sdk_socket_result(unsafe { gienah_sdk_tcp_listen(port) }).map(|_| ())
    }

    fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
        let rc = unsafe { gienah_sdk_tcp_accept() };
        if rc == -1 {
            Ok(None)
        } else {
            sdk_socket_result(rc).map(|id| Some(id as SocketId))
        }
    }

    fn tcp_connect(&mut self, host: &str, port: u16) -> Result<SocketId, HalError> {
        let ip = gienah_hal::parse_ipv4(host).ok_or(HalError::InvalidChannel)?;
        sdk_socket_result(unsafe { gienah_sdk_tcp_connect(ip.as_ptr(), port) })
            .map(|id| id as SocketId)
    }

    fn tcp_is_connected(&mut self, sock: SocketId) -> bool {
        unsafe { gienah_sdk_tcp_is_connected(sock) != 0 }
    }

    fn tcp_connection_status(&mut self, sock: SocketId) -> Result<bool, HalError> {
        sdk_socket_result(unsafe { gienah_sdk_tcp_connection_status(sock) }).map(|s| s == 1)
    }

    fn tcp_send(&mut self, sock: SocketId, data: &[u8]) -> Result<usize, HalError> {
        if data.is_empty() {
            return Ok(0);
        }
        sdk_socket_result(unsafe { gienah_sdk_tcp_send(sock, data.as_ptr(), data.len()) })
    }

    fn tcp_recv(&mut self, sock: SocketId, buf: &mut [u8]) -> Result<usize, HalError> {
        if buf.is_empty() {
            return Ok(0);
        }
        sdk_socket_result(unsafe { gienah_sdk_tcp_recv(sock, buf.as_mut_ptr(), buf.len()) })
    }

    fn tcp_close(&mut self, sock: SocketId) -> Result<(), HalError> {
        sdk_socket_result(unsafe { gienah_sdk_tcp_close(sock) }).map(|_| ())
    }

    fn tcp_abort(&mut self, sock: SocketId) -> Result<(), HalError> {
        sdk_socket_result(unsafe { gienah_sdk_tcp_abort(sock) }).map(|_| ())
    }
}

/// Negative return values are the bounded raw lwIP bridge's error contract.
fn sdk_socket_result(rc: i32) -> Result<usize, HalError> {
    match rc {
        value if value >= 0 => Ok(value as usize),
        -1 => Err(HalError::InvalidChannel),
        -2 => Err(HalError::NotAttached),
        -3 => Err(HalError::Busy),
        _ => Err(HalError::ProtocolError),
    }
}

// ============================================================================
// Coordinated SPI NOR Flash & SystemControl Adapters
// ============================================================================

pub struct OnboardSdkFlash;

impl OnboardSdkFlash {
    pub const fn new() -> Self {
        Self
    }
}

impl FlashStorage for OnboardSdkFlash {
    fn driver_name(&self) -> &'static str {
        "esp8266-spi-flash(4MB)"
    }

    fn flash_capacity_bytes(&self) -> u32 {
        FLASH_TOTAL_BYTES
    }

    fn file_sectors(&self) -> Option<(u32, u32)> {
        FILE_SECTORS
    }

    fn config_sector_offsets(&self) -> (u32, u32) {
        (CONFIG_SECTOR_A, CONFIG_SECTOR_B)
    }

    fn ota_region(&self) -> (u32, u32) {
        (OTA_SLOT1_OFFSET, OTA_SLOT1_CAPACITY)
    }

    fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<(), HalError> {
        let Some(end) = offset.checked_add(buf.len() as u32) else {
            return Err(HalError::InvalidChannel);
        };
        if end > FLASH_TOTAL_BYTES {
            return Err(HalError::InvalidChannel);
        }
        let mut pos = 0usize;
        // SDK flash transfers require aligned buffers even for an unaligned caller.
        let mut scratch = [0u32; 32];
        while pos < buf.len() {
            let cur = offset + (pos as u32);
            let start = (cur & 3) as usize;
            let n = (128 - start).min(buf.len() - pos);
            let raw_len = (n + start + 3) & !3;
            if unsafe { gienah_sdk_flash_read(cur & !3, scratch.as_mut_ptr(), raw_len as u32) } != 0
            {
                return Err(HalError::ProtocolError);
            }
            let bytes =
                unsafe { core::slice::from_raw_parts(scratch.as_ptr().cast::<u8>(), raw_len) };
            buf[pos..pos + n].copy_from_slice(&bytes[start..start + n]);
            pos += n;
        }
        Ok(())
    }

    fn erase_sector(&mut self, sector_offset: u32) -> Result<(), HalError> {
        if (sector_offset & (FLASH_SECTOR_BYTES - 1)) != 0
            || !is_writable_flash_range(sector_offset, FLASH_SECTOR_BYTES)
        {
            return Err(HalError::InvalidChannel);
        }
        let sec = (sector_offset / FLASH_SECTOR_BYTES) as u16;
        if unsafe { gienah_sdk_flash_erase_sector(sec) } == 0 {
            Ok(())
        } else {
            Err(HalError::ProtocolError)
        }
    }

    fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), HalError> {
        if !is_writable_flash_range(offset, data.len() as u32) {
            return Err(HalError::InvalidChannel);
        }
        let mut pos = 0usize;
        while pos < data.len() {
            let cur = offset + (pos as u32);
            let aligned = cur & !3;
            let in_word = (cur & 3) as usize;
            let n = (4 - in_word).min(data.len() - pos);
            let mut bytes = [0xFFu8; 4];
            bytes[in_word..in_word + n].copy_from_slice(&data[pos..pos + n]);
            let word = u32::from_le_bytes(bytes);
            if unsafe { gienah_sdk_flash_write(aligned, &word, 4) } != 0 {
                return Err(HalError::ProtocolError);
            }
            pos += n;
        }
        Ok(())
    }
}

pub struct OnboardSdkSysControl {
    chip_id: u32,
}

impl OnboardSdkSysControl {
    pub const fn new(chip_id: u32) -> Self {
        Self { chip_id }
    }
}

impl SystemControl for OnboardSdkSysControl {
    fn platform_heap(&self) -> Option<gienah_hal::PlatformHeap> {
        let mut stats = gienah_hal::PlatformHeap::default();
        unsafe { gienah_sdk_heap_stats(&mut stats) };
        Some(stats)
    }

    fn random_u32(&mut self) -> u32 {
        unsafe { gienah_sdk_random_u32() }
    }

    fn chip_id(&self) -> u32 {
        self.chip_id
    }

    fn cpu_freq_mhz(&self) -> u16 {
        160
    }

    fn reset_reason(&self) -> &'static str {
        match unsafe { gienah_sdk_reset_reason() } {
            0 => "Power-On",
            1 => "Hardware WDT",
            2 => "Exception",
            3 => "Software WDT",
            4 => "Software Restart",
            5 => "Deep-Sleep Wake",
            6 => "External Pin",
            _ => "Normal Boot",
        }
    }

    fn firmware_size_bytes(&self) -> u32 {
        // The Arduino packer stores the body length at 0x1010. The appended
        // GNSE footer is outside its own checksum and adds 16 bytes.
        let mut body = 0u32;
        if unsafe { gienah_sdk_flash_read(0x1010, &mut body, 4) } == 0
            && (0x1018..=OTA_SLOT1_CAPACITY - 16).contains(&body)
        {
            body + 16
        } else {
            0
        }
    }

    fn validate_ota_image(&mut self, ota_offset: u32, image_size: u32) -> Result<(), HalError> {
        if ota_offset != OTA_SLOT1_OFFSET || image_size == 0 || image_size > OTA_SLOT1_CAPACITY {
            return Err(HalError::InvalidChannel);
        }
        let mut media = OnboardSdkFlash::new();
        gienah_bootloader::esp8266::validate_sdk_eboot_update(
            |at, buf| media.read(at, buf),
            ota_offset,
            image_size,
        )
        .map_err(|_| HalError::ProtocolError)
    }

    fn apply_ota_and_reboot(&mut self, ota_offset: u32, image_size: u32) -> Result<(), HalError> {
        self.validate_ota_image(ota_offset, image_size)?;
        let mut words = [0u32; 32];
        words[0] = 0xEB00_1000;
        words[1] = 0x0000_0001;
        words[2] = ota_offset;
        words[3] = 0x0000_0000;
        words[4] = image_size;
        let mut raw_124 = [0u8; 124];
        for i in 0..31 {
            raw_124[i * 4..i * 4 + 4].copy_from_slice(&words[i].to_le_bytes());
        }
        words[31] = eboot_crc32(&raw_124);
        unsafe {
            if gienah_sdk_rtc_write(words.as_ptr(), 32) != 0 {
                return Err(HalError::ProtocolError);
            }
            reboot_board();
        }
    }

    fn reboot(&mut self) -> Result<(), HalError> {
        reboot_board()
    }
}

fn reboot_board() -> ! {
    #[cfg(feature = "panel-link")]
    panel_uart::PanelUart::stop();
    unsafe { gienah_sdk_reboot() }
}

// ============================================================================
// Static Hardware Instances & Entry Points Called by `sdk_bridge.c`
// ============================================================================

struct SyncStatic<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncStatic<T> {}

#[cfg(not(feature = "panel-link"))]
static BOARD_UART0: SyncStatic<Uart0> = SyncStatic(UnsafeCell::new(Uart0::new()));
#[cfg(feature = "panel-link")]
static BOARD_CONSOLE: SyncStatic<panel_uart::RamConsole> =
    SyncStatic(UnsafeCell::new(panel_uart::RamConsole::new()));
static BOARD_GPIO: SyncStatic<Esp8266GpioBank> =
    SyncStatic(UnsafeCell::new(Esp8266GpioBank::new()));
static BOARD_PWM: SyncStatic<Esp8266Pwm> = SyncStatic(UnsafeCell::new(Esp8266Pwm::new()));
static BOARD_ADC: SyncStatic<Esp8266Adc> = SyncStatic(UnsafeCell::new(Esp8266Adc::new()));
static BOARD_FLASH: SyncStatic<OnboardSdkFlash> =
    SyncStatic(UnsafeCell::new(OnboardSdkFlash::new()));
static BOARD_SYS: SyncStatic<OnboardSdkSysControl> =
    SyncStatic(UnsafeCell::new(OnboardSdkSysControl::new(0x8266_EE)));
static BOARD_NET: SyncStatic<OnboardWifiNetStack> =
    SyncStatic(UnsafeCell::new(OnboardWifiNetStack::new()));
static BOARD_I2C: SyncStatic<MaybeUninit<SoftI2c<Esp8266OpenDrainPin, Esp8266OpenDrainPin>>> =
    SyncStatic(UnsafeCell::new(MaybeUninit::uninit()));
#[cfg(feature = "ext-oled")]
static BOARD_OLED: SyncStatic<Ssd1306SharedI2c> =
    SyncStatic(UnsafeCell::new(Ssd1306SharedI2c::new()));
#[cfg(feature = "iot-base")]
static LAST_HEARTBEAT_MS: SyncStatic<u32> = SyncStatic(UnsafeCell::new(0));

#[cfg(feature = "shell")]
fn cmd_chip(_args: &str, out: &mut dyn Write) {
    let info = ChipInfo::read();
    let free_dram = unsafe { gienah_sdk_free_heap() };
    let _ = writeln!(
        out,
        "ESP8266EX ChipID: 0x{:06X} | MAC: {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} | SDK/lwIP Free DRAM: {} B",
        info.chip_id,
        info.mac[0],
        info.mac[1],
        info.mac[2],
        info.mac[3],
        info.mac[4],
        info.mac[5],
        free_dram
    );
}

#[cfg(feature = "shell")]
fn split_word(s: &str) -> (&str, &str) {
    let s = s.trim();
    match s.find(' ') {
        Some(i) => (&s[..i], s[i + 1..].trim()),
        None => (s, ""),
    }
}

#[cfg(feature = "shell")]
fn relay_snapshot() -> CRelayInfo {
    let mut info = CRelayInfo {
        relay_enabled: 0,
        ap_active: 0,
        napt_active: 0,
        connected_stations: 0,
        dhcp_leases: 0,
        ap_ip: [0; 4],
        dns_ip: [0; 4],
        ap_ssid: [0; 32],
        ap_ssid_len: 0,
    };
    unsafe {
        gienah_sdk_wifi_relay_status(&mut info);
    }
    info
}

#[cfg(feature = "shell")]
fn cmd_relay(args: &str, out: &mut dyn Write) {
    let (sub, rest) = split_word(args);
    match sub {
        "" | "status" => {
            let r = relay_snapshot();
            let sl = (r.ap_ssid_len as usize).min(32);
            let ssid = core::str::from_utf8(&r.ap_ssid[..sl]).unwrap_or("");
            let _ = writeln!(
                out,
                "Wi-Fi Relay: enabled={} ap={} napt={}",
                r.relay_enabled != 0,
                if r.ap_active != 0 { "ONLINE" } else { "OFF" },
                if r.napt_active != 0 { "ACTIVE" } else { "OFF" }
            );
            let _ = writeln!(
                out,
                "  Hotspot : ssid='{}' ip={}.{}.{}.{}/24 clients={} leases={} dns={}.{}.{}.{}",
                ssid,
                r.ap_ip[0],
                r.ap_ip[1],
                r.ap_ip[2],
                r.ap_ip[3],
                r.connected_stations,
                r.dhcp_leases,
                r.dns_ip[0],
                r.dns_ip[1],
                r.dns_ip[2],
                r.dns_ip[3]
            );
        }
        "on" => {
            if unsafe { gienah_sdk_wifi_set_relay(1) } == 0 {
                let r = relay_snapshot();
                let sl = (r.ap_ssid_len as usize).min(32);
                let ssid = core::str::from_utf8(&r.ap_ssid[..sl]).unwrap_or("");
                let _ = writeln!(
                    out,
                    "Wi-Fi NAPT relay enabled: '{}' @ {}.{}.{}.{}/24",
                    ssid, r.ap_ip[0], r.ap_ip[1], r.ap_ip[2], r.ap_ip[3]
                );
            } else {
                let _ = writeln!(out, "Failed to enable Wi-Fi relay");
            }
        }
        "off" => {
            if unsafe { gienah_sdk_wifi_set_relay(0) } == 0 {
                let _ = writeln!(out, "Wi-Fi NAPT relay disabled (STA-only mode)");
            } else {
                let _ = writeln!(out, "Failed to disable Wi-Fi relay");
            }
        }
        "ap" => {
            let (ssid, pass) = split_word(rest);
            if ssid.is_empty() {
                let _ = writeln!(out, "Usage: relay ap <ssid> [password_8_to_63_chars]");
                return;
            }
            let rc = unsafe {
                gienah_sdk_wifi_set_relay_ap(ssid.as_ptr(), ssid.len(), pass.as_ptr(), pass.len())
            };
            if rc == 0 {
                let _ = writeln!(out, "Relay hotspot updated: ssid='{}'", ssid);
            } else {
                let _ = writeln!(
                    out,
                    "Invalid AP credentials or mode error (password must be empty or 8..63 ASCII chars)"
                );
            }
        }
        _ => {
            let _ = writeln!(
                out,
                "Usage: relay [status | on | off | ap <ssid> [password]]"
            );
        }
    }
}

#[no_mangle]
pub extern "C" fn gienah_rust_init() {
    for (pin, owner) in [
        (1, Owner::CONSOLE),
        (3, Owner::CONSOLE),
        (4, Owner::I2C),
        (5, Owner::I2C),
        (2, Owner::LED),
        (0, Owner::BUTTON),
    ] {
        reserve_pin(pin, owner).expect("conflicting board pin");
    }
    #[cfg(feature = "panel-link")]
    let console_ref = {
        // Protect the UART0-swapped pins and its CPU interrupt from GPIO
        // consumers. The original GPIO1/3 remain reserved for ROM recovery.
        use gienah_os::resource::{reserve, Resource};
        reserve_pin(13, Owner::BOARD).expect("conflicting panel RX");
        reserve_pin(15, Owner::BOARD).expect("conflicting panel TX");
        reserve(Resource::Irq(5), Owner::BOARD).expect("conflicting UART IRQ"); // SDK ETS_UART_INUM
        unsafe { &mut *BOARD_CONSOLE.0.get() }
    };
    #[cfg(not(feature = "panel-link"))]
    let console_ref = unsafe {
        *BOARD_UART0.0.get() = Uart0::init(UART_APB_HZ, CONSOLE_BAUD);
        &mut *BOARD_UART0.0.get()
    };

    let _led_pin = GpioPin::into_output(BOARD_LED_PIN, true);
    let chip = ChipInfo::read();

    unsafe {
        *BOARD_SYS.0.get() = OnboardSdkSysControl::new(chip.chip_id);
        device::register_gpio_named(
            "gpio0",
            "esp8266-gpio(0..5,12..16)",
            &mut *BOARD_GPIO.0.get(),
        )
        .expect("register gpio0");
        device::register_pwm_named("pwm0", "esp8266-sigmadelta-pwm", &mut *BOARD_PWM.0.get())
            .expect("register pwm0");
        device::register_adc_named("adc0", "esp8266-sar-adc(A0)", &mut *BOARD_ADC.0.get())
            .expect("register adc0");
        device::register_flash_named("flash0", &mut *BOARD_FLASH.0.get()).expect("register flash0");
        device::register_sys_control_named("sys0", &mut *BOARD_SYS.0.get()).expect("register sys0");
        let i2c_ref = (*BOARD_I2C.0.get()).write(SoftI2c::new(
            Esp8266OpenDrainPin::new(I2C_SDA_PIN),
            Esp8266OpenDrainPin::new(I2C_SCL_PIN),
            80,
        ));
        device::register_i2c_named("i2c0", "soft-i2c(SDA=IO4,SCL=IO5)", i2c_ref)
            .expect("register i2c0");
        #[cfg(feature = "ext-oled")]
        device::register_display_named("disp0", &mut *BOARD_OLED.0.get()).expect("register disp0");
        device::register_net_named("net0", &mut *BOARD_NET.0.get()).expect("register net0");
    }

    gienah_os::init(
        "ESP8266 NodeMCU (Onboard 2.4GHz Wi-Fi)",
        "Tensilica Xtensa LX106",
        CPU_HZ,
        console_ref,
    );

    let (d0, _w0, _b0) = device::probe_all();
    let n0 = device::find("net0")
        .and_then(|id| device::describe(id).ok())
        .map(|d| d.state)
        .unwrap_or(gienah_hal::PlugState::Unmounted);
    kinfo!(
        "ESP8266 ChipID=0x{:06X} MAC={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        chip.chip_id,
        chip.mac[0],
        chip.mac[1],
        chip.mac[2],
        chip.mac[3],
        chip.mac[4],
        chip.mac[5]
    );
    kinfo!(
        "Peripheral discovery: disp0={} | net0={}",
        d0.as_str(),
        n0.as_str()
    );

    #[cfg(feature = "shell")]
    let _ = shell::register_command(
        "chip",
        "Show ESP8266 OTP ChipID, MAC & lwIP free DRAM",
        cmd_chip,
    );
    #[cfg(feature = "shell")]
    let _ = shell::register_command_with_secret(
        "relay",
        "Control Wi-Fi AP & lwIP2 NAPT relay (status/on/off/ap)",
        cmd_relay,
        |prefix| shell::secret_after_subcommand(prefix, b"ap", 1),
    );

    #[cfg(feature = "shell")]
    gienah_os::runtime::diagnostics().expect("system commands");
    #[cfg(feature = "iot-base")]
    {
        // This product is an application gateway, not an IP router. Keep
        // the provisioning/recovery AP, but drop it after a station join
        // and avoid allocating a permanent NAPT table on the SDK heap.
        #[cfg(feature = "panel-link")]
        unsafe {
            if gienah_sdk_wifi_set_relay(0) != 0 {
                kinfo!("[WiFi] Station mode pending setup");
            }
        }
        let env_ssid = option_env!("GIENAH_WIFI_SSID").unwrap_or("");
        let env_pass = option_env!("GIENAH_WIFI_PWD").unwrap_or("");
        let env_mqtt_host = option_env!("GIENAH_MQTT_HOST").unwrap_or("");
        let env_mqtt_port = option_env!("GIENAH_MQTT_PORT")
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(1883);

        iot::init_iot_nonblocking(env_ssid, env_pass, env_mqtt_host, env_mqtt_port);
    }
    #[cfg(feature = "panel-link")]
    // SDK init_done has already run. Enabling reception after product
    // initialization avoids receiving into a full ring during seed/defaults
    // Flash operations. The session handshake handles an absent panel.
    panel_uart::PanelUart::init();
    #[cfg(feature = "shell")]
    shell::start_nonblocking_shell();
}

#[no_mangle]
pub extern "C" fn gienah_rust_tick(now_ms: u32) {
    gienah_os::runtime::external_tick(now_ms);
    #[cfg(feature = "panel-link")]
    panel_uart::PanelUart::poll(now_ms);
    #[cfg(feature = "shell")]
    shell::poll_nonblocking_shell();
    #[cfg(feature = "iot-base")]
    iot::poll_iot_nonblocking(now_ms);

    #[cfg(feature = "iot-base")]
    report_health(now_ms);
}

// Do not reserve the console-formatting buffers across each worker poll.
#[cfg(feature = "iot-base")]
#[inline(never)]
fn report_health(now_ms: u32) {
    unsafe {
        let last_hb = &mut *LAST_HEARTBEAT_MS.0.get();
        if now_ms.wrapping_sub(*last_hb) >= 15_000 {
            *last_hb = now_ms;
            let st = device::with_net(|n| Ok(n.station_status()))
                .unwrap_or_else(|_| WifiStationStatus::disconnected());
            let (mqtt_ok, led_mode, visits) =
                iot::with_iot_state(|s| (s.mqtt_connected, s.led.state_name(), s.page_visits));
            let mut relay = CRelayInfo {
                relay_enabled: 0,
                ap_active: 0,
                napt_active: 0,
                connected_stations: 0,
                dhcp_leases: 0,
                ap_ip: [0; 4],
                dns_ip: [0; 4],
                ap_ssid: [0; 32],
                ap_ssid_len: 0,
            };
            gienah_sdk_wifi_relay_status(&mut relay);
            kinfo!(
                "up={}s | wifi={}({}.{}.{}.{}, {}dBm) | relay={}({} clients) | mqtt={} | led={} | visits={} | dram_free={}B",
                now_ms / 1000,
                if st.connected { "UP" } else { "WAIT" },
                st.ip[0],
                st.ip[1],
                st.ip[2],
                st.ip[3],
                st.rssi,
                if relay.napt_active != 0 { "NAPT" } else if relay.ap_active != 0 { "AP" } else { "OFF" },
                relay.connected_stations,
                if mqtt_ok { "ONLINE" } else { "WAIT" },
                led_mode,
                visits,
                gienah_sdk_free_heap()
            );
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    console::write_emergency_fmt(format_args!("\n[ESP8266 PANIC] {}\n", info));
    reboot_board()
}
