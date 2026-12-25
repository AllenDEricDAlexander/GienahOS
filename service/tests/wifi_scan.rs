#![cfg(feature = "wifi-scan")]

use gienah_hal::{
    HalError, NetStack, PlugState, SocketId, WifiApInfo, WifiEncryption, WifiStationStatus,
};
use gienah_kernel::Timeout;
use gienah_os_core::device;
use gienah_service::wifi_probe::{try_scan, MAX_REPORT_APS};

struct ScanNet {
    first_scan: bool,
}

impl NetStack for ScanNet {
    fn driver_name(&self) -> &'static str {
        "scan-test-network"
    }
    fn probe(&mut self) -> bool {
        true
    }
    fn poll(&mut self) -> Result<(), HalError> {
        Ok(())
    }
    fn station_status(&self) -> WifiStationStatus {
        let mut status = WifiStationStatus::disconnected();
        status.connected = true;
        status.ssid[..3].copy_from_slice(b"Lab");
        status.ssid_len = 3;
        status
    }
    fn connect_ap(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
        Err(HalError::Unsupported)
    }
    fn start_config_portal(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
        Err(HalError::Unsupported)
    }
    fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
        Err(HalError::Unsupported)
    }
    fn scan_networks(&mut self, aps: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
        if self.first_scan {
            self.first_scan = false;
            return Err(HalError::Busy);
        }
        let total_found = aps.len() + 1;
        aps.fill(WifiApInfo::from_parts(
            "Guest",
            "00:11:22:33:44:55",
            -45,
            6,
            WifiEncryption::Wpa2Psk,
        ));
        // A faulty driver can report an oversized count. The consumer must
        // still see only the available buffer entries.
        Ok((total_found, total_found))
    }
    fn tcp_listen(&mut self, _: u16) -> Result<(), HalError> {
        Err(HalError::Unsupported)
    }
    fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
        Err(HalError::Unsupported)
    }
    fn tcp_connect(&mut self, _: &str, _: u16) -> Result<SocketId, HalError> {
        Err(HalError::Unsupported)
    }
    fn tcp_is_connected(&mut self, _: SocketId) -> bool {
        false
    }
    fn tcp_send(&mut self, _: SocketId, _: &[u8]) -> Result<usize, HalError> {
        Err(HalError::Unsupported)
    }
    fn tcp_recv(&mut self, _: SocketId, _: &mut [u8]) -> Result<usize, HalError> {
        Err(HalError::Unsupported)
    }
    fn tcp_close(&mut self, _: SocketId) -> Result<(), HalError> {
        Err(HalError::Unsupported)
    }
}

#[test]
fn scan_exports_bounded_results_and_releases_leases_on_every_exit() {
    let handle =
        device::register_net_named("net0", Box::leak(Box::new(ScanNet { first_scan: true })))
            .unwrap();
    assert_eq!(
        device::probe(handle, Timeout::Immediate),
        Ok(PlugState::Online)
    );

    // Driver failure never reaches the consumer.
    assert_eq!(
        try_scan::<()>(|_, _, _| panic!("consume called after a driver error")),
        Err(HalError::Busy)
    );

    let total = try_scan(|station, aps, found| {
        assert_eq!(station.ssid_str(), "Lab");
        assert_eq!(aps.len(), MAX_REPORT_APS);
        assert_eq!(aps[0].ssid_str(), "Guest");
        // The network lease is released before invoking the callback.
        assert_eq!(device::with_net(|_| Ok(())), Ok(()));
        // The result slice stays reserved while the caller uses it.
        assert_eq!(
            try_scan::<()>(|_, _, _| panic!("unexpected nested scan")),
            Err(HalError::Timeout)
        );
        Ok(found)
    });
    assert_eq!(total, Ok(MAX_REPORT_APS + 1));

    assert_eq!(
        try_scan::<()>(|_, _, _| Err(HalError::Cancelled)),
        Err(HalError::Cancelled)
    );
    assert_eq!(try_scan(|_, aps, _| Ok(aps.len())), Ok(MAX_REPORT_APS));
}
