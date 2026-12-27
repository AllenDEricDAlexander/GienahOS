//! Run the board's real serial, Web and MQTT policy on the LX106. Only the
//! radio/TCP backend and the serial adapter differ from the SDK target.
use gienah_kernel::{delay_ms, spawn, tick_count, KernelError, Timeout};
use gienah_os::{
    device,
    io::IoOptions,
    iot::{
        self,
        panel::{self, PanelIo, UartStats},
    },
    resource::Owner,
    watchdog,
};

pub fn start() -> Result<(), KernelError> {
    spawn("node_gateway", 4, 12288, worker, core::ptr::null_mut()).map(|_| ())
}

fn worker(_: *mut ()) {
    esp8266_hal::Uart0::enable_batch_rx();
    crate::openeth::register().expect("QEMU OpenCores TCP backend");
    iot::init_iot_nonblocking("", "", "", 0);
    let client = watchdog::status()
        .enabled
        .then(|| watchdog::subscribe_named("node_gateway", 10_000).expect("gateway watchdog"));
    let mut uart = Uart::default();
    let mut network_at = tick_count().wrapping_sub(5);
    loop {
        if let Some(w) = &client {
            w.pulse();
        }
        let now = tick_count();
        panel::poll(now, &mut uart);
        if now.wrapping_sub(network_at) >= 5 {
            iot::poll_iot_nonblocking(now);
            network_at = now;
        }
        delay_ms(1);
    }
}

#[derive(Default)]
struct Uart(UartStats);

fn uart<R>(f: impl FnOnce(&mut dyn gienah_hal::SerialPort) -> R) -> Option<R> {
    let handle = device::find("uart0")?;
    device::with_serial_request(
        handle,
        IoOptions::new(Owner::CONSOLE, Timeout::Immediate),
        |serial| Ok(f(serial)),
    )
    .ok()
}

impl PanelIo for Uart {
    fn read(&mut self, dst: &mut [u8]) -> usize {
        let n = uart(|port| {
            let mut n = 0;
            for slot in dst {
                match port.try_read_byte_checked() {
                    Ok(Some(byte)) => {
                        *slot = byte;
                        n += 1;
                    }
                    Ok(None) => break,
                    Err(_) => {
                        self.0.rx_errors = self.0.rx_errors.wrapping_add(1);
                        break;
                    }
                }
            }
            n
        })
        .unwrap_or(0);
        self.0.rx_high_water = self.0.rx_high_water.max(n as u32);
        n
    }

    fn try_write(&mut self, frame: &[u8]) -> bool {
        // LX60 has one UART. Keep supervisor diagnostics outside the COBS
        // frame via an extra delimiter. The relay logs text separately.
        uart(|port| {
            port.write_byte(0);
            for &b in frame {
                port.write_byte(b);
            }
            port.flush();
        })
        .is_some()
    }
    fn stats(&self) -> UartStats {
        self.0
    }
}
