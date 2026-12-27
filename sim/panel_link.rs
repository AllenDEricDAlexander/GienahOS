//! Dual-QEMU fixture. Use the machine's actual emulated UART in place of
//! its interactive shell. 0xf0..0xf4 are host-only test controls, never
//! part of the physical protocol or a hardware firmware entry point.
use crate::{cell::SyncCell, device, io::IoOptions, resource::Owner, watchdog};
use gienah_hal::{HalError, SerialPort};
use gienah_kernel::{delay_ms, spawn, tick_count, KernelError, Timeout};
pub use gienah_service::panel_link::Sample;
use gienah_service::{
    panel_link::{Event, Role, Session},
    panel_wire::{Decoder, Error, Frame, MAX_WIRE},
};

static ROLE: SyncCell<Option<Role>> = SyncCell::new(None);

pub fn start_panel(sample: fn() -> Sample, set: fn(u8) -> Option<u8>) -> Result<(), KernelError> {
    start(Role::Panel { sample, set }, 5120)
}

pub fn start_gateway() -> Result<(), KernelError> {
    start(Role::Gateway, 3328)
}

fn start(role: Role, stack: usize) -> Result<(), KernelError> {
    ROLE.try_with(|r| *r = Some(role)).expect("single link");
    spawn("link_test", 2, stack, task, core::ptr::null_mut()).map(|_| ())
}

fn uart<R>(f: impl FnOnce(&mut dyn SerialPort) -> Result<R, HalError>) -> R {
    let handle = device::find("uart0").expect("test UART");
    device::with_serial_request(
        handle,
        IoOptions::new(Owner::CONSOLE, Timeout::from_ms(100)),
        f,
    )
    .expect("test UART access")
}

fn write(data: &[u8]) {
    uart(|port| {
        for &byte in data {
            port.write_byte(byte);
        }
        port.flush();
        Ok(())
    });
}

fn send(f: &Frame) {
    let mut wire = [0u8; MAX_WIRE + 1];
    let len = f.encode(&mut wire[1..]).expect("link frame");
    // The leading delimiter separates any diagnostic text written between frames.
    write(&wire[..len + 1]);
}

struct Fixture {
    boot: u32,
    session: Session,
    crc: u32,
    malformed: u32,
}

impl Fixture {
    fn event(&self, e: Event) {
        match e {
            Event::None => {}
            Event::Tx(f) => send(&f),
            Event::Completed { seq, status, value } => {
                self.reply(0xf4, seq, &[status as u8, value.unwrap_or(255)])
            }
        }
    }

    fn reply(&self, kind: u8, seq: u16, payload: &[u8]) {
        send(&Frame::new(kind, self.boot, self.session.peer(), seq, payload).expect("test reply"));
    }

    fn receive(&mut self, now: u32, frame: &Frame) {
        let event = match (frame.kind, frame.boot_id, frame.peer_boot, frame.payload()) {
            (0xf1, 0, 0, [value]) => self.session.set_brightness(now, frame.seq, *value),
            (0xf2, 0, 0, []) => {
                let c = &self.session.counters;
                let mut data = [0u8; 33];
                data[0] = self.session.online(now) as u8;
                let stats = [
                    self.crc,
                    self.malformed + c.invalid,
                    c.duplicates,
                    c.applied,
                    c.retries,
                    c.stale,
                    c.samples,
                    now,
                ];
                for (out, num) in data[1..].chunks_exact_mut(4).zip(stats) {
                    out.copy_from_slice(&num.to_le_bytes());
                }
                self.reply(0xf3, frame.seq, &data);
                return;
            }
            _ => self.session.receive(now, frame),
        };
        self.event(event);
    }
}

fn task(_: *mut ()) {
    let role = ROLE.try_with(Option::take).flatten().expect("link role");
    let client = watchdog::status()
        .enabled
        .then(|| watchdog::subscribe_named("link_test", 1000).expect("link heartbeat"));
    let mut decoder = Decoder::new();
    let mut fixture: Option<Fixture> = None;
    write(b"LINK_READY\0");
    loop {
        if let Some(c) = &client {
            c.pulse();
        }
        if let Some(sim) = &mut fixture {
            let e = sim.session.poll(tick_count());
            sim.event(e);
        }
        // Release the UART before invoking any application code.
        let mut input = [0u8; 64];
        let len = uart(|port| {
            let mut n = 0;
            while n < input.len() {
                let Some(b) = port.try_read_byte_checked()? else {
                    break;
                };
                input[n] = b;
                n += 1;
            }
            Ok(n)
        });
        for b in &input[..len] {
            let Some(result) = decoder.push(*b) else {
                continue;
            };
            if let Some(sim) = &mut fixture {
                match result {
                    Ok(f) => sim.receive(tick_count(), &f),
                    Err(Error::Crc) => sim.crc += 1,
                    Err(_) => sim.malformed += 1,
                }
            } else if let Ok(f) = result {
                // QEMU has no persistent boot counter. The harness supplies
                // a unique nonzero test boot ID before this session starts.
                if f.kind == 0xf0
                    && f.boot_id != 0
                    && f.peer_boot == 0
                    && f.seq == 0
                    && f.payload().is_empty()
                {
                    fixture = Some(Fixture {
                        boot: f.boot_id,
                        session: Session::new(role, f.boot_id),
                        crc: 0,
                        malformed: 0,
                    });
                }
            }
        }
        delay_ms(1);
    }
}
