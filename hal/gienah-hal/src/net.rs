//! Pluggable Multi-Socket TCP/IP & Wi-Fi Network Stack Abstraction (`NetStack`).
//!
//! Enables 100% pure-Rust `no_std` upper-layer protocols (HTTP/1.1 Web Console, MQTT 3.1.1 Client,
//! Streaming HTTP OTA, and 2.4 GHz Wi-Fi AP Probe) to run identically across:
//! - External UART `ESP-AT` Wi-Fi co-processors (`AtNetStack`, `AT+CIPMUX=1`)
//! - SPI Ethernet / Wi-Fi controllers (e.g. `W5500`)
//! - QEMU / Host virtual & live-bridged TCP sockets

use crate::HalError;

/// Parse a decimal dotted IPv4 address consistently across firmware and
/// transports. Reject signs, ambiguous leading zeroes and extra components.
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    s.trim()
        .parse::<core::net::Ipv4Addr>()
        .ok()
        .map(|ip| ip.octets())
}

#[cfg(test)]
mod tests {
    #[test]
    fn transport_and_firmware_share_strict_ipv4_literals() {
        assert_eq!(
            super::parse_ipv4(" 192.168.0.255 "),
            Some([192, 168, 0, 255])
        );
        for bad in [
            "10.0.0",
            "10.0.0.256",
            "10.0.0.+1",
            "10.0.0.01",
            "10.0.0.1:1883",
            "10.0.0.1.0",
        ] {
            assert_eq!(super::parse_ipv4(bad), None);
        }
    }
}

/// Logical socket descriptor (`0 .. MAX_NET_SOCKETS - 1`).
pub type SocketId = u8;

/// Maximum concurrent sockets multiplexed by a lightweight embedded `NetStack` (matches `ESP-AT` `0..4`).
pub const MAX_NET_SOCKETS: usize = 4;

/// 802.11 wireless encryption mode reported by AP scans (matches `WifiScanMessage` JSON contract).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiEncryption {
    Open,
    Wep,
    WpaPsk,
    Wpa2Psk,
    WpaWpa2Psk,
    Unknown,
}

impl WifiEncryption {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Wep => "WEP",
            Self::WpaPsk => "WPA_PSK",
            Self::Wpa2Psk => "WPA2_PSK",
            Self::WpaWpa2Psk => "WPA_WPA2_PSK",
            Self::Unknown => "UNKNOWN",
        }
    }

    pub const fn from_at_ecn(ecn: u8) -> Self {
        match ecn {
            0 => Self::Open,
            1 => Self::Wep,
            2 => Self::WpaPsk,
            3 => Self::Wpa2Psk,
            4 => Self::WpaWpa2Psk,
            _ => Self::Unknown,
        }
    }
}

/// Discovered 2.4 GHz Access Point entry from an active Wi-Fi scan (`AT+CWLAP`).
#[derive(Debug, Clone, Copy)]
pub struct WifiApInfo {
    pub ssid: [u8; 32],
    pub ssid_len: u8,
    pub bssid: [u8; 17],
    pub bssid_len: u8,
    pub rssi: i8,
    pub channel: u8,
    pub encryption: WifiEncryption,
}

impl WifiApInfo {
    pub const fn empty() -> Self {
        Self {
            ssid: [0; 32],
            ssid_len: 0,
            bssid: [0; 17],
            bssid_len: 0,
            rssi: -100,
            channel: 1,
            encryption: WifiEncryption::Unknown,
        }
    }

    pub fn from_parts(
        ssid_s: &str,
        bssid_s: &str,
        rssi: i8,
        channel: u8,
        encryption: WifiEncryption,
    ) -> Self {
        let mut item = Self::empty();
        let sb = ssid_s.as_bytes();
        let sl = sb.len().min(item.ssid.len());
        item.ssid[..sl].copy_from_slice(&sb[..sl]);
        item.ssid_len = sl as u8;

        let bb = bssid_s.as_bytes();
        let bl = bb.len().min(item.bssid.len());
        item.bssid[..bl].copy_from_slice(&bb[..bl]);
        item.bssid_len = bl as u8;

        item.rssi = rssi;
        item.channel = channel;
        item.encryption = encryption;
        item
    }

    pub fn ssid_str(&self) -> &str {
        core::str::from_utf8(&self.ssid[..self.ssid_len as usize]).unwrap_or("")
    }

    pub fn bssid_str(&self) -> &str {
        core::str::from_utf8(&self.bssid[..self.bssid_len as usize]).unwrap_or("00:00:00:00:00:00")
    }
}

/// Current Wi-Fi Station link snapshot (`IP`, `SSID`, `RSSI`, `channel`).
#[derive(Debug, Clone, Copy)]
pub struct WifiStationStatus {
    pub connected: bool,
    pub ip: [u8; 4],
    pub ssid: [u8; 32],
    pub ssid_len: u8,
    pub rssi: i8,
    pub channel: u8,
}

impl WifiStationStatus {
    pub const fn disconnected() -> Self {
        Self {
            connected: false,
            ip: [0, 0, 0, 0],
            ssid: [0; 32],
            ssid_len: 0,
            rssi: -100,
            channel: 0,
        }
    }

    pub fn ssid_str(&self) -> &str {
        core::str::from_utf8(&self.ssid[..self.ssid_len as usize]).unwrap_or("")
    }
}

/// Pluggable Multi-Socket TCP/IP & Wi-Fi Network Interface.
pub trait NetStack {
    fn driver_name(&self) -> &'static str;

    /// Probe whether the network co-processor / NIC is physically present and responsive.
    fn probe(&mut self) -> bool;

    /// Pump incoming wire/UART frames and update internal socket ring buffers.
    fn poll(&mut self) -> Result<(), HalError>;

    /// Query current Wi-Fi association, IPv4 address, RSSI, and RF channel.
    fn station_status(&self) -> WifiStationStatus;

    /// Request station association. A zero address means the request was
    /// accepted, with no DHCP lease yet. Poll station_status for connectivity.
    fn connect_ap(&mut self, ssid: &str, password: &str) -> Result<[u8; 4], HalError>;

    /// Start fallback SoftAP provisioning hotspot (e.g. `ESP8266-IoT-Setup` @ `192.168.4.1`).
    fn start_config_portal(
        &mut self,
        ap_ssid: &str,
        ap_password: &str,
    ) -> Result<[u8; 4], HalError>;

    /// Disconnect without erasing stored Wi-Fi credentials.
    fn disconnect_ap(&mut self) -> Result<(), HalError> {
        Err(HalError::Unsupported)
    }

    /// Disconnect and stop automatic reconnection. The product must clear
    /// its persistent configuration separately. Modules vary in whether
    /// this operation also erases their own nonvolatile credentials.
    fn clear_wifi_credentials(&mut self) -> Result<(), HalError>;

    /// Scan surrounding 2.4 GHz Wi-Fi networks into `out`, returning the number of APs stored
    /// and the total number of APs observed `(stored, total_found)`.
    fn scan_networks(&mut self, out: &mut [WifiApInfo]) -> Result<(usize, usize), HalError>;

    /// Bind and listen on a local TCP server port (e.g. HTTP port `80`).
    fn tcp_listen(&mut self, port: u16) -> Result<(), HalError>;

    /// Poll for a newly active inbound client connection on the listening TCP port.
    fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError>;

    /// Open an outbound TCP client connection to `host:port` (e.g. MQTT `1883` or OTA HTTP `8080`).
    fn tcp_connect(&mut self, host: &str, port: u16) -> Result<SocketId, HalError>;

    /// Check whether `sock` is currently open/connected.
    fn tcp_is_connected(&mut self, sock: SocketId) -> bool;

    /// Status of an outbound connection attempt. Drivers that distinguish a
    /// pending handshake from a failed connection should return
    /// `Err(HalError::NotAttached)` when the socket can no longer connect.
    /// Legacy drivers can continue reporting false for either condition.
    fn tcp_connection_status(&mut self, sock: SocketId) -> Result<bool, HalError> {
        Ok(self.tcp_is_connected(sock))
    }

    /// Non-blocking write of `data` bytes to `sock`.
    fn tcp_send(&mut self, sock: SocketId, data: &[u8]) -> Result<usize, HalError>;

    /// Non-blocking read of up to `buf.len()` available bytes from `sock` (`0` = no data yet).
    fn tcp_recv(&mut self, sock: SocketId, buf: &mut [u8]) -> Result<usize, HalError>;

    /// Close `sock` and release its link slot.
    fn tcp_close(&mut self, sock: SocketId) -> Result<(), HalError>;

    /// Abandon a failed connection and discard pending I/O where supported.
    /// Unlike a graceful close, no pending transmission needs to be delivered.
    fn tcp_abort(&mut self, sock: SocketId) -> Result<(), HalError> {
        self.tcp_close(sock)
    }
}
