#![cfg(feature = "http-server")]

use std::sync::{Arc, Mutex};

use gienah_hal::{HalError, NetStack, PlugState, SocketId, WifiApInfo, WifiStationStatus};
use gienah_kernel::Timeout;
use gienah_os_core::device;
use gienah_service::{
    http::{HttpMethod, ParsedHttpRequest},
    http_server::{
        BodyBuffer, HeaderBuffer, HttpBuffers, HttpServer, RequestHandler, RequestProgress,
        ResponseBody,
    },
};

const REQUEST: &str = "POST /hello HTTP/1.1\r\nContent-Length: 7\r\n\r\nexample";
const HEADER: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n";

#[derive(Default)]
struct NetworkState {
    fail_bind: bool,
    bind_count: usize,
    accepted: bool,
    connected: bool,
    inbound: Vec<u8>,
    rx_at: usize,
    recv_count: usize,
    sent: Vec<u8>,
    busy_send: bool,
    close_count: usize,
}

struct TestNet(Arc<Mutex<NetworkState>>);
impl NetStack for TestNet {
    fn driver_name(&self) -> &'static str {
        "http-test-network"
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
        Err(HalError::Unsupported)
    }
    fn start_config_portal(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
        Err(HalError::Unsupported)
    }
    fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
        Err(HalError::Unsupported)
    }
    fn scan_networks(&mut self, _: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
        Ok((0, 0))
    }
    fn tcp_listen(&mut self, port: u16) -> Result<(), HalError> {
        assert_eq!(port, 8080);
        let mut state = self.0.lock().unwrap();
        state.bind_count += 1;
        if state.fail_bind {
            state.fail_bind = false;
            Err(HalError::Busy)
        } else {
            Ok(())
        }
    }
    fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
        let mut state = self.0.lock().unwrap();
        if state.accepted {
            Ok(None)
        } else {
            state.accepted = true;
            state.connected = true;
            Ok(Some(1))
        }
    }
    fn tcp_connect(&mut self, _: &str, _: u16) -> Result<SocketId, HalError> {
        Err(HalError::Unsupported)
    }
    fn tcp_is_connected(&mut self, _: SocketId) -> bool {
        self.0.lock().unwrap().connected
    }
    fn tcp_send(&mut self, _: SocketId, bytes: &[u8]) -> Result<usize, HalError> {
        assert!(bytes.len() <= 256);
        let mut state = self.0.lock().unwrap();
        if state.busy_send {
            state.busy_send = false;
            return Err(HalError::Busy);
        }
        let n = bytes.len().min(7);
        state.sent.extend_from_slice(&bytes[..n]);
        Ok(n)
    }
    fn tcp_recv(&mut self, _: SocketId, out: &mut [u8]) -> Result<usize, HalError> {
        let mut state = self.0.lock().unwrap();
        state.recv_count += 1;
        let n = (state.inbound.len() - state.rx_at).min(out.len()).min(7);
        out[..n].copy_from_slice(&state.inbound[state.rx_at..state.rx_at + n]);
        state.rx_at += n;
        Ok(n)
    }
    fn tcp_close(&mut self, _: SocketId) -> Result<(), HalError> {
        let mut state = self.0.lock().unwrap();
        state.connected = false;
        state.close_count += 1;
        Ok(())
    }
}

#[derive(Default)]
struct SlowHandler {
    calls: usize,
    complete: usize,
    resets: usize,
    wait_forever: bool,
}
impl RequestHandler for SlowHandler {
    fn poll_request(
        &mut self,
        req: &ParsedHttpRequest<'_>,
        _: u32,
        header: &mut HeaderBuffer,
        body: &mut BodyBuffer,
    ) -> Result<RequestProgress, HalError> {
        assert_eq!(req.method, HttpMethod::Post);
        assert_eq!(req.path, "/hello");
        assert_eq!(req.body, "example");
        self.calls += 1;
        if self.wait_forever || self.calls < 3 {
            return Ok(RequestProgress::Pending);
        }
        self.complete += 1;
        header.set_str(HEADER);
        body.set_str("OK");
        Ok(RequestProgress::Ready(ResponseBody::Buffer))
    }
    fn reset(&mut self) {
        self.resets += 1;
    }
}

#[test]
fn server_retries_bind_preserves_deferred_request_and_closes_once_after_send() {
    // Separate integration-test process keeps the global device registry
    // independent from any product or MQTT host mocks.
    let state = Arc::new(Mutex::new(NetworkState {
        fail_bind: true,
        inbound: REQUEST.as_bytes().to_vec(),
        busy_send: true,
        ..NetworkState::default()
    }));
    let handle =
        device::register_net_named("net0", Box::leak(Box::new(TestNet(state.clone())))).unwrap();
    assert_eq!(
        device::probe(handle, Timeout::Immediate),
        Ok(PlugState::Online)
    );

    let mut server = HttpServer::new(8080);
    let mut buffers = HttpBuffers::new();
    let mut handler = SlowHandler::default();
    let ip = Some([192, 168, 5, 10]);

    server.poll(0, ip, &mut buffers, &mut handler);
    assert_eq!(state.lock().unwrap().bind_count, 1);
    server.poll(500, ip, &mut buffers, &mut handler);
    assert_eq!(state.lock().unwrap().bind_count, 1);

    let mut now = 1_000;
    while handler.calls == 0 {
        server.poll(now, ip, &mut buffers, &mut handler);
        now += 10;
        assert!(now < 2_000);
    }
    let recv_count = state.lock().unwrap().recv_count;
    // Additional wire bytes must never modify the in-flight request while
    // its handler is pending.
    state
        .lock()
        .unwrap()
        .inbound
        .extend_from_slice(b"other request");

    while state.lock().unwrap().close_count == 0 {
        server.poll(now, ip, &mut buffers, &mut handler);
        now += 10;
        assert!(now < 3_000);
    }
    let network = state.lock().unwrap();
    assert_eq!(network.bind_count, 2);
    assert_eq!(network.recv_count, recv_count);
    assert_eq!(network.sent, [HEADER.as_bytes(), b"OK"].concat());
    assert_eq!(network.close_count, 1);
    assert_eq!(handler.calls, 3);
    assert_eq!(handler.complete, 1);
    assert!(handler.resets >= 2);
    drop(network);

    // Exercise a second client whose route never finishes.
    {
        let mut network = state.lock().unwrap();
        network.accepted = false;
        network.inbound = REQUEST.as_bytes().to_vec();
        network.rx_at = 0;
        network.sent.clear();
    }
    handler.wait_forever = true;
    let before = handler.calls;
    server.request_rebind();
    let accepted_at = now;
    while handler.calls == before {
        server.poll(now, ip, &mut buffers, &mut handler);
        now += 10;
        assert!(now < accepted_at + 1_000);
    }
    server.poll(accepted_at + 15_000, ip, &mut buffers, &mut handler);
    let network = state.lock().unwrap();
    assert_eq!(network.bind_count, 3);
    assert_eq!(network.close_count, 2);
    assert!(network.sent.is_empty());
    assert_eq!(handler.complete, 1);
    drop(network);
    device::detach(handle, Timeout::Immediate).unwrap();
}
