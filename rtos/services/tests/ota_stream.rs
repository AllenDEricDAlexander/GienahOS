#![cfg(feature = "ota")]
//! Real OTA state machine over a fragmented transport and a NOR enforcing
//! one-way programming. The image matrix also runs this with both update.bin files.
use gienah_hal::{
    FlashStorage, HalError, NetStack, PlugState, SocketId, WifiApInfo, WifiStationStatus,
};
use gienah_os_core::device;
use gienah_service::{
    crypto::Md5,
    ota::{OtaManager, OtaStepEvent},
};
use std::sync::{Arc, Mutex};

const BASE: u32 = 0x10_0000;
const CAPACITY: u32 = 960 * 1024;
const SECTOR: usize = 4096;
const REQUEST: &[u8] =
    b"GET /node.bin HTTP/1.1\r\nHost: 192.0.2.1:8080\r\nConnection: close\r\n\r\n";

#[derive(Default)]
struct Medium {
    data: Vec<u8>,
    erased: usize,
    programmed: usize,
    corrupt: bool,
}
struct Nor(Arc<Mutex<Medium>>);

impl FlashStorage for Nor {
    fn driver_name(&self) -> &'static str {
        "ota-media"
    }
    fn flash_capacity_bytes(&self) -> u32 {
        4 * 1024 * 1024
    }
    fn config_sector_offsets(&self) -> (u32, u32) {
        (0x3f_9000, 0x3f_a000)
    }
    fn ota_region(&self) -> (u32, u32) {
        (BASE, CAPACITY)
    }
    fn read(&mut self, offset: u32, out: &mut [u8]) -> Result<(), HalError> {
        let state = self.0.lock().unwrap();
        let at = (offset - BASE) as usize;
        out.copy_from_slice(&state.data[at..at + out.len()]);
        if state.corrupt && at >= SECTOR {
            out[0] ^= 1;
        }
        Ok(())
    }
    fn erase_sector(&mut self, offset: u32) -> Result<(), HalError> {
        let mut state = self.0.lock().unwrap();
        // Never erase an adjacent partition or erase a previously written page.
        assert_eq!(offset, BASE + state.erased as u32);
        assert!(state.erased + SECTOR <= CAPACITY as usize);
        let start = state.erased;
        state.data[start..start + SECTOR].fill(0xff);
        state.erased += SECTOR;
        Ok(())
    }
    fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), HalError> {
        let mut state = self.0.lock().unwrap();
        let at = (offset - BASE) as usize;
        assert_eq!(at, state.programmed);
        assert!(at + data.len() <= state.erased);
        for (cell, byte) in state.data[at..].iter_mut().zip(data) {
            assert_eq!(*cell, 0xff);
            *cell &= *byte;
        }
        state.programmed += data.len();
        Ok(())
    }
}

#[derive(Default)]
struct Wire {
    request: Vec<u8>,
    reply: Vec<u8>,
    offset: usize,
    calls: usize,
    closes: usize,
    stall: bool,
}
struct Peer(Arc<Mutex<Wire>>);
impl NetStack for Peer {
    fn driver_name(&self) -> &'static str {
        "ota-peer"
    }
    fn probe(&mut self) -> bool {
        true
    }
    fn poll(&mut self) -> Result<(), HalError> {
        Ok(())
    }
    fn station_status(&self) -> WifiStationStatus {
        WifiStationStatus::disconnected()
    }
    fn connect_ap(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
        unreachable!()
    }
    fn start_config_portal(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
        unreachable!()
    }
    fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
        unreachable!()
    }
    fn scan_networks(&mut self, _: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
        unreachable!()
    }
    fn tcp_listen(&mut self, _: u16) -> Result<(), HalError> {
        unreachable!()
    }
    fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
        unreachable!()
    }
    fn tcp_connect(&mut self, host: &str, port: u16) -> Result<SocketId, HalError> {
        assert_eq!((host, port), ("192.0.2.1", 8080));
        Ok(2)
    }
    fn tcp_is_connected(&mut self, _: SocketId) -> bool {
        let wire = self.0.lock().unwrap();
        wire.offset < wire.reply.len() && wire.closes == 0
    }
    fn tcp_send(&mut self, _: SocketId, bytes: &[u8]) -> Result<usize, HalError> {
        let mut wire = self.0.lock().unwrap();
        wire.calls += 1;
        if wire.stall || wire.calls % 5 == 1 {
            return Err(HalError::Busy);
        }
        if wire.calls % 5 == 2 {
            return Ok(0);
        }
        let count = bytes.len().min(7);
        wire.request.extend_from_slice(&bytes[..count]);
        Ok(count)
    }
    fn tcp_recv(&mut self, _: SocketId, buf: &mut [u8]) -> Result<usize, HalError> {
        let mut wire = self.0.lock().unwrap();
        assert_eq!(wire.request, REQUEST);
        wire.calls += 1;
        if wire.calls % 13 == 0 {
            return Err(HalError::Busy);
        }
        if wire.calls % 17 == 0 {
            return Ok(0);
        }
        let chunk = if wire.offset < 80 { 9 } else { 217 };
        let n = buf.len().min(chunk).min(wire.reply.len() - wire.offset);
        buf[..n].copy_from_slice(&wire.reply[wire.offset..wire.offset + n]);
        wire.offset += n;
        Ok(n)
    }
    fn tcp_close(&mut self, _: SocketId) -> Result<(), HalError> {
        self.0.lock().unwrap().closes += 1;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Case {
    Valid,
    BadDigest,
    Truncated,
    FaultyRead,
    Stalled,
}

#[test]
fn fragmented_ota_stages_exact_image_and_fails_closed_on_faults() {
    let wire = Arc::new(Mutex::new(Wire::default()));
    let flash = Arc::new(Mutex::new(Medium::default()));
    device::register_net(Box::leak(Box::new(Peer(wire.clone()))));
    device::register_flash(Box::leak(Box::new(Nor(flash.clone()))));
    assert_eq!(device::probe_net(), PlugState::Online);
    let fixture: Vec<u8> = (0..(SECTOR * 3 + 93)).map(|i| (i * 71) as u8).collect();
    let mut sources = vec![fixture];
    for env in ["GIENAH_TEST_GNBE", "GIENAH_TEST_GNSE"] {
        if let Some(path) = std::env::var_os(env) {
            let image = std::fs::read(path).unwrap();
            assert!(image.len() > SECTOR && image.len() <= CAPACITY as usize);
            assert_eq!(
                &image[image.len() - 16..image.len() - 12],
                &env.as_bytes()[12..]
            );
            sources.push(image);
        }
    }
    for (index, image) in sources.iter().enumerate() {
        let mut md5 = Md5::new();
        md5.update(image);
        let digest = md5.finalize_hex();
        let digest = std::str::from_utf8(&digest).unwrap();
        for case in [
            Case::Valid,
            Case::BadDigest,
            Case::Truncated,
            Case::FaultyRead,
            Case::Stalled,
        ] {
            if index > 0 && case != Case::Valid {
                continue;
            }
            let digest = if case == Case::BadDigest {
                "00000000000000000000000000000000"
            } else {
                digest
            };
            let mut reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nx-MD5: {}\r\n\r\n",
                image.len(),
                digest
            )
            .into_bytes();
            reply.extend_from_slice(image);
            if case == Case::Truncated {
                reply.pop();
            }
            *wire.lock().unwrap() = Wire {
                reply,
                stall: case == Case::Stalled,
                ..Wire::default()
            };
            *flash.lock().unwrap() = Medium {
                data: vec![0; CAPACITY as usize],
                corrupt: case == Case::FaultyRead,
                ..Medium::default()
            };
            let mut ota = OtaManager::new();
            assert!(ota.schedule(
                "update",
                "v2",
                "http://192.0.2.1:8080/node.bin",
                image.len() as u32
            ));
            let mut now = u32::MAX - 57;
            let mut handoffs = 0;
            let mut failure = None;
            for _ in 0..20_000 {
                now = now.wrapping_add(10);
                match ota.step(now) {
                    OtaStepEvent::Progress {
                        status: "FAILED",
                        message,
                        ..
                    } => {
                        failure = Some(message);
                        break;
                    }
                    OtaStepEvent::TriggerReboot {
                        ota_offset,
                        image_size,
                    } => {
                        assert_eq!((ota_offset, image_size), (BASE, image.len() as u32));
                        handoffs += 1;
                        assert!(matches!(
                            ota.step(now.wrapping_add(1000)),
                            OtaStepEvent::None
                        ));
                        break;
                    }
                    _ => {}
                }
            }
            let medium = flash.lock().unwrap();
            assert_eq!(wire.lock().unwrap().closes, 1);
            if case == Case::Valid {
                assert_eq!(failure.as_ref().map(|m| m.as_str()), None);
                assert_eq!(handoffs, 1);
                assert_eq!(ota.last_status(), "REBOOT_PENDING");
                assert_eq!(medium.programmed, image.len());
                assert_eq!(medium.erased, image.len().div_ceil(SECTOR) * SECTOR);
                assert_eq!(&medium.data[..image.len()], image.as_slice());
                println!(
                    "Staged {} B with {} sector erases, verified readback and one handoff",
                    image.len(),
                    medium.erased / SECTOR
                );
            } else {
                assert_eq!(handoffs, 0);
                assert!(!ota.is_busy());
                let expected = match case {
                    Case::BadDigest => "MD5 mismatch",
                    Case::Truncated => "closed prematurely",
                    Case::FaultyRead => "readback failed",
                    Case::Stalled => "timeout",
                    Case::Valid => unreachable!(),
                };
                assert!(failure.unwrap().as_str().contains(expected), "{case:?}");
            }
        }
    }
}
