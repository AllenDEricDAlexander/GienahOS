use gienah_drivers::mpu6050_dmp as dmp;

use gienah_hal::{HalError, I2cBus};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

const MPU_ADDR: u8 = 0x68;
const IMAGE_BYTES: usize = 3062;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Operation {
    Write(Vec<u8>),
    Read(u8, usize),
    Delay(u32),
}

struct MockBus {
    registers: [u8; 128],
    memory: [u8; 12 * 256],
    fifo: VecDeque<u8>,
    fifo_count_override: Option<u16>,
    identity: u8,
    factory_revision: u8,
    product_id: u8,
    factory_trim: [u8; 4],
    regular_packets: Vec<[i16; 6]>,
    stimulated_packets: Vec<[i16; 6]>,
    post_sample: [i16; 6],
    capture_overflow: bool,
    capture_partial: usize,
    regular_settle_required_ms: u32,
    fail_bias_read: bool,
    corrupt_bias_read: bool,
    fail_restore_read: bool,
    corrupt_self_test_config: bool,
    memory_writes: usize,
    trace: Rc<RefCell<Vec<Operation>>>,
    fail_read: Option<(u8, HalError)>,
    fail_write: Option<(u8, HalError)>,
    corrupt_register: Option<u8>,
    corrupt_memory_at: Option<usize>,
}

impl MockBus {
    fn new() -> Self {
        let mut registers = [0; 128];
        registers[0x75] = MPU_ADDR;
        Self {
            registers,
            memory: [0; 12 * 256],
            fifo: VecDeque::new(),
            fifo_count_override: None,
            identity: MPU_ADDR,
            factory_revision: 2,
            product_id: 5,
            factory_trim: [1, 1, 1, 0x15],
            regular_packets: vec![[20, -12, 2070, 100, -60, 25]; 50],
            stimulated_packets: vec![[716, 684, 2766, 3375, -3335, 3300]; 50],
            post_sample: [160, -96, 16_560, 13, -8, 3],
            capture_overflow: false,
            capture_partial: 0,
            regular_settle_required_ms: 0,
            fail_bias_read: false,
            corrupt_bias_read: false,
            fail_restore_read: false,
            corrupt_self_test_config: false,
            memory_writes: 0,
            trace: Rc::new(RefCell::new(Vec::new())),
            fail_read: None,
            fail_write: None,
            corrupt_register: None,
            corrupt_memory_at: None,
        }
    }

    fn memory_offset(&self, length: usize) -> usize {
        let bank = self.registers[0x6d] as usize;
        let offset = self.registers[0x6e] as usize;
        assert!(bank < 12);
        assert!(length <= 16 && offset + length <= 256);
        bank * 256 + offset
    }

    fn advance_memory(&mut self, length: usize) {
        self.registers[0x6e] = self.registers[0x6e].wrapping_add(length as u8);
    }

    fn initialize(&mut self, image: &[u8]) -> Result<(), HalError> {
        let trace = self.trace.clone();
        dmp::initialize(self, image, |ms| {
            trace.borrow_mut().push(Operation::Delay(ms));
        })
    }

    fn initialize_calibrated(&mut self, image: &[u8]) -> Result<bool, HalError> {
        let trace = self.trace.clone();
        dmp::initialize_calibrated(self, image, |ms| {
            trace.borrow_mut().push(Operation::Delay(ms));
        })
    }

    fn initialize_with_bias_status(
        &mut self,
        image: &[u8],
    ) -> Result<dmp::BiasCalibration, HalError> {
        let trace = self.trace.clone();
        dmp::initialize_with_bias_status(self, image, |ms| {
            trace.borrow_mut().push(Operation::Delay(ms));
        })
    }

    fn initialize_with_diagnostics(
        &mut self,
        image: &[u8],
    ) -> Result<dmp::BiasDiagnostics, HalError> {
        let trace = self.trace.clone();
        dmp::initialize_with_diagnostics(self, image, |ms| {
            trace.borrow_mut().push(Operation::Delay(ms));
        })
    }

    fn initialize_gyro_bias_with_diagnostics(
        &mut self,
        image: &[u8],
    ) -> Result<dmp::BiasDiagnostics, HalError> {
        let trace = self.trace.clone();
        dmp::initialize_gyro_bias_with_diagnostics(self, image, |ms| {
            trace.borrow_mut().push(Operation::Delay(ms));
        })
    }

    fn initialize_upright_with_diagnostics(
        &mut self,
        image: &[u8],
    ) -> Result<dmp::BiasDiagnostics, HalError> {
        let trace = self.trace.clone();
        dmp::initialize_upright_with_diagnostics(self, image, |ms| {
            trace.borrow_mut().push(Operation::Delay(ms));
        })
    }

    fn set_stationary_accel(&mut self, accel: [i16; 3]) {
        // The same constant 0.34 g factory-trim stimulus, independent of
        // the direction of the static 1 g reference. ±16 g test to ±2 g.
        for (i, value) in accel.into_iter().enumerate() {
            for packet in &mut self.regular_packets {
                packet[i] = value;
            }
            for packet in &mut self.stimulated_packets {
                packet[i] = value + 696;
            }
            self.post_sample[i] = value * 8;
        }
    }

    fn has_enabled_dmp(&self) -> bool {
        self.trace
            .borrow()
            .contains(&Operation::Write(vec![0x6a, 0xc0]))
    }

    fn has_uploaded_memory(&self) -> bool {
        self.trace
            .borrow()
            .iter()
            .any(|op| matches!(op, Operation::Write(bytes) if bytes[0] == 0x6f))
    }
}

impl I2cBus for MockBus {
    fn write(&mut self, addr7: u8, bytes: &[u8]) -> Result<(), HalError> {
        assert_eq!(addr7, MPU_ADDR);
        assert!(bytes.len() >= 2 && bytes.len() <= 17);
        let reg = bytes[0];
        self.trace
            .borrow_mut()
            .push(Operation::Write(bytes.to_vec()));
        if let Some((target, error)) = self.fail_write {
            if target == reg {
                return Err(error);
            }
        }

        match reg {
            0x6b if bytes == [0x6b, 0x80] => {
                // Reset returns power state to sleep and clears the device state.
                self.registers.fill(0);
                self.registers[0x75] = self.identity;
                self.registers[0x07] = self.factory_revision & 1;
                self.registers[0x09] = (self.factory_revision >> 1) & 1;
                self.registers[0x0b] = (self.factory_revision >> 2) & 1;
                self.registers[0x0c] = self.product_id;
                self.registers[0x0d..0x11].copy_from_slice(&self.factory_trim);
                self.registers[0x6b] = 0x40;
                self.memory.fill(0);
                self.fifo.clear();
                self.memory_writes = 0;
            }
            0x6d => {
                assert_eq!(bytes.len(), 3, "Bank and starting offset share one write");
                self.registers[0x6d] = bytes[1];
                self.registers[0x6e] = bytes[2];
            }
            0x6f => {
                let payload = &bytes[1..];
                let offset = self.memory_offset(payload.len());
                self.memory[offset..offset + payload.len()].copy_from_slice(payload);
                self.memory_writes += 1;
                self.advance_memory(payload.len());
            }
            0x6a if bytes == [0x6a, 0x0c] => {
                // Reset bits are self-clearing.
                self.registers[0x6a] = 0;
                self.fifo.clear();
            }
            0x23 if bytes == [0x23, 0x78] => {
                assert_eq!(self.registers[0x6a], 0x40);
                assert_eq!(self.registers[0x19], 0);
                assert_eq!(self.registers[0x1a], 1);
                let stimulus = self.registers[0x1b] & 0xe0 != 0;
                assert_eq!(self.registers[0x1b], if stimulus { 0xe0 } else { 0 });
                assert_eq!(self.registers[0x1c], if stimulus { 0xf8 } else { 0x18 });
                let packets = if stimulus {
                    &self.stimulated_packets
                } else {
                    &self.regular_packets
                };
                // Model one stale old-range packet if FIFO is enabled before
                // the simulated sensor has settled. This checks the ordering
                // of the new delay; actual settling time must be measured.
                let unsettled = !stimulus && self.regular_settle_required_ms != 0 && {
                    let trace = self.trace.borrow();
                    let range_write = trace
                        .iter()
                        .rposition(|op| *op == Operation::Write(vec![0x1c, 0x18]))
                        .unwrap();
                    let waited: u32 = trace[range_write + 1..]
                        .iter()
                        .filter_map(|op| match op {
                            Operation::Delay(ms) => Some(*ms),
                            _ => None,
                        })
                        .sum();
                    waited < self.regular_settle_required_ms
                };
                self.fifo.clear();
                for (index, packet) in packets.iter().enumerate() {
                    for (i, axis) in packet.iter().copied().enumerate() {
                        let axis = if unsettled && index == 0 && i < 3 {
                            axis.saturating_mul(8)
                        } else {
                            axis
                        };
                        self.fifo.extend(axis.to_be_bytes());
                    }
                }
                for _ in 0..self.capture_partial {
                    self.fifo.push_back(0xff);
                }
                if self.capture_overflow {
                    self.registers[0x3a] |= 0x10;
                }
                self.registers[0x23] = 0x78;
            }
            _ => {
                let offset = reg as usize;
                self.registers[offset..offset + bytes.len() - 1].copy_from_slice(&bytes[1..]);
            }
        }
        Ok(())
    }

    fn read(&mut self, _addr7: u8, _buffer: &mut [u8]) -> Result<(), HalError> {
        panic!("MPU6050 register reads must use repeated-start transactions")
    }

    fn write_read(&mut self, addr7: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError> {
        assert_eq!(addr7, MPU_ADDR);
        assert_eq!(wr.len(), 1);
        let reg = wr[0];
        self.trace.borrow_mut().push(Operation::Read(reg, rd.len()));
        if let Some((target, error)) = self.fail_read {
            if target == reg {
                return Err(error);
            }
        }
        if self.fail_restore_read
            && reg == 0x1b
            && self.memory_writes >= IMAGE_BYTES.div_ceil(16)
            && self.registers[0x1b] == 0x18
        {
            return Err(HalError::BusNack);
        }

        match reg {
            0x6f => {
                let offset = self.memory_offset(rd.len());
                // The first 192 memory writes upload the original image.
                // Fault injection after those writes must target bias readback.
                if self.memory_writes > IMAGE_BYTES.div_ceil(16) && self.fail_bias_read {
                    return Err(HalError::Timeout);
                }
                rd.copy_from_slice(&self.memory[offset..offset + rd.len()]);
                if let Some(address) = self.corrupt_memory_at {
                    if (offset..offset + rd.len()).contains(&address) {
                        rd[address - offset] ^= 1;
                    }
                }
                if self.memory_writes > IMAGE_BYTES.div_ceil(16) && self.corrupt_bias_read {
                    rd[0] ^= 1;
                }
                self.advance_memory(rd.len());
            }
            0x72 => {
                let count = self.fifo_count_override.unwrap_or(self.fifo.len() as u16);
                assert_eq!(rd.len(), 2);
                rd.copy_from_slice(&count.to_be_bytes());
            }
            0x74 => {
                if rd.len() == 12 {
                    assert_eq!(self.registers[0x6a], 0x40);
                    assert_eq!(self.registers[0x23], 0);
                } else {
                    assert_eq!(rd.len(), 32, "Read exactly one complete DMP packet");
                }
                for byte in rd {
                    *byte = self.fifo.pop_front().expect("FIFO underflow in driver");
                }
            }
            0x3b => {
                assert_eq!(rd.len(), 14);
                assert_eq!(self.registers[0x1b], 0x18);
                assert_eq!(self.registers[0x1c], 0);
                rd.fill(0);
                for i in 0..3 {
                    rd[2 * i..2 * i + 2].copy_from_slice(&self.post_sample[i].to_be_bytes());
                    rd[8 + 2 * i..8 + 2 * i + 2]
                        .copy_from_slice(&self.post_sample[3 + i].to_be_bytes());
                }
            }
            _ => {
                let offset = reg as usize;
                rd.copy_from_slice(&self.registers[offset..offset + rd.len()]);
                if self.corrupt_register == Some(reg) {
                    rd[0] ^= 0x08;
                }
                if self.corrupt_self_test_config
                    && reg == 0x1b
                    && self.memory_writes >= IMAGE_BYTES.div_ceil(16)
                    && self.registers[0x1b] != 0x18
                {
                    rd[0] ^= 0x08;
                }
                if reg == 0x3a {
                    self.registers[offset] = 0;
                }
            }
        }
        Ok(())
    }
}

fn test_image() -> Vec<u8> {
    // Non-repeating bank and offset patterns detect accidental address wrap.
    (0..IMAGE_BYTES)
        .map(|i| ((i * 37 + i / 256 * 11) % 251) as u8)
        .collect()
}

#[test]
fn reset_configure_upload_every_chunk_and_enable() {
    let image = test_image();
    let mut bus = MockBus::new();
    bus.initialize(&image).unwrap();
    assert_eq!(&bus.memory[..IMAGE_BYTES], image.as_slice());
    assert!(bus.memory[IMAGE_BYTES..].iter().all(|&byte| byte == 0));

    let trace = bus.trace.borrow();
    assert_eq!(
        &trace[..3],
        &[
            Operation::Write(vec![0x6b, 0x80]),
            Operation::Delay(100),
            Operation::Write(vec![0x6b, 0]),
        ]
    );
    let delays: Vec<u32> = trace
        .iter()
        .filter_map(|operation| match operation {
            Operation::Delay(ms) => Some(*ms),
            _ => None,
        })
        .collect();
    assert_eq!(delays, [100, 50, 50]);

    let first_upload = trace
        .iter()
        .position(|op| op == &Operation::Write(vec![0x6d, 0, 0]))
        .unwrap();
    let mut next = first_upload;
    for (i, chunk) in image.chunks(16).enumerate() {
        let offset = i * 16;
        let select = Operation::Write(vec![0x6d, (offset >> 8) as u8, offset as u8]);
        let mut write = vec![0x6f];
        write.extend_from_slice(chunk);
        assert_eq!(
            &trace[next..next + 4],
            &[
                select.clone(),
                Operation::Write(write),
                select,
                Operation::Read(0x6f, chunk.len()),
            ],
            "DMP memory offset 0x{offset:04x}"
        );
        next += 4;
    }
    // The final 6-byte chunk ends at byte 3061, and every chunk has been
    // read back before the DMP program start address or enable is touched.
    assert_eq!(
        &trace[next..],
        &[
            Operation::Write(vec![0x70, 4, 0]),
            Operation::Read(0x70, 2),
            Operation::Write(vec![0x38, 0]),
            Operation::Write(vec![0x23, 0]),
            Operation::Write(vec![0x6a, 0]),
            Operation::Write(vec![0x6a, 0x0c]),
            Operation::Delay(50),
            Operation::Write(vec![0x6a, 0xc0]),
            Operation::Write(vec![0x38, 2]),
            Operation::Write(vec![0x23, 0]),
            Operation::Read(0x6a, 1),
            Operation::Read(0x38, 1),
            Operation::Read(0x23, 1),
        ]
    );
    for (reg, value) in [
        (0x6b, 1),
        (0x6c, 0),
        (0x1b, 0x18),
        (0x1c, 0),
        (0x19, 4),
        (0x1a, 2),
        (0x37, 0x80),
        (0x23, 0),
        (0x6a, 0xc0),
        (0x38, 2),
        (0x70, 4),
        (0x71, 0),
    ] {
        assert_eq!(bus.registers[reg], value, "register 0x{reg:02x}");
    }
}

#[test]
fn invalid_image_never_touches_the_sensor() {
    for len in [0, IMAGE_BYTES - 1, IMAGE_BYTES + 1] {
        let mut bus = MockBus::new();
        assert_eq!(bus.initialize(&vec![0; len]), Err(HalError::Unsupported));
        assert!(bus.trace.borrow().is_empty());
    }
}

#[test]
fn wrong_identity_or_sensor_configuration_prevents_upload() {
    let image = test_image();
    let mut wrong_sensor = MockBus::new();
    wrong_sensor.identity = 0x70;
    assert_eq!(wrong_sensor.initialize(&image), Err(HalError::Unsupported));
    assert!(!wrong_sensor.has_uploaded_memory());
    assert!(!wrong_sensor.has_enabled_dmp());

    let mut bad_config = MockBus::new();
    bad_config.corrupt_register = Some(0x1b);
    assert_eq!(bad_config.initialize(&image), Err(HalError::ProtocolError));
    assert!(!bad_config.has_uploaded_memory());
    assert!(!bad_config.has_enabled_dmp());
}

#[test]
fn corrupted_memory_or_bus_failure_never_enables_dmp() {
    let image = test_image();
    let mut corrupted = MockBus::new();
    corrupted.corrupt_memory_at = Some(0x0203);
    assert_eq!(corrupted.initialize(&image), Err(HalError::ProtocolError));
    assert!(corrupted.has_uploaded_memory());
    assert!(!corrupted.has_enabled_dmp());
    assert_eq!(&corrupted.memory[..0x0210], &image[..0x0210]);
    assert!(corrupted.memory[0x0210..].iter().all(|&byte| byte == 0));

    let mut failed_write = MockBus::new();
    failed_write.fail_write = Some((0x6f, HalError::Timeout));
    assert_eq!(failed_write.initialize(&image), Err(HalError::Timeout));
    assert!(!failed_write.has_enabled_dmp());

    let mut failed_read = MockBus::new();
    failed_read.fail_read = Some((0x6f, HalError::BusNack));
    assert_eq!(failed_read.initialize(&image), Err(HalError::BusNack));
    assert!(!failed_read.has_enabled_dmp());

    let mut bad_entry = MockBus::new();
    bad_entry.corrupt_register = Some(0x70);
    assert_eq!(bad_entry.initialize(&image), Err(HalError::ProtocolError));
    assert!(!bad_entry.has_enabled_dmp());
}

#[test]
fn empty_partial_and_complete_fifo_preserve_packet_boundaries() {
    let mut bus = MockBus::new();
    assert_eq!(dmp::read_packet(&mut bus), Ok(None));
    assert_eq!(
        &*bus.trace.borrow(),
        &[Operation::Read(0x3a, 1), Operation::Read(0x72, 2)]
    );
    bus.trace.borrow_mut().clear();
    bus.fifo.extend(0..31);
    assert_eq!(dmp::read_packet(&mut bus), Ok(None));
    assert_eq!(bus.fifo.len(), 31);
    assert_eq!(
        &*bus.trace.borrow(),
        &[Operation::Read(0x3a, 1), Operation::Read(0x72, 2)]
    );

    // A complete packet followed by a partially written next packet.
    bus.fifo.extend(31..63);
    bus.trace.borrow_mut().clear();
    let first = core::array::from_fn(|i| i as u8);
    assert_eq!(dmp::read_packet(&mut bus), Ok(Some(first)));
    assert_eq!(bus.fifo.len(), 31);
    assert_eq!(
        &*bus.trace.borrow(),
        &[
            Operation::Read(0x3a, 1),
            Operation::Read(0x72, 2),
            Operation::Read(0x74, 32),
        ]
    );
    assert_eq!(dmp::read_packet(&mut bus), Ok(None));
    bus.fifo.push_back(63);
    let second = core::array::from_fn(|i| 32 + i as u8);
    assert_eq!(dmp::read_packet(&mut bus), Ok(Some(second)));
    assert!(bus.fifo.is_empty());
}

#[test]
fn overflow_excess_backlog_and_io_errors_are_not_silently_recovered() {
    let mut overflow = MockBus::new();
    overflow.registers[0x3a] = 0x10;
    assert_eq!(
        dmp::read_packet(&mut overflow),
        Err(HalError::ProtocolError)
    );
    assert_eq!(&*overflow.trace.borrow(), &[Operation::Read(0x3a, 1)]);

    for count in [64, 65, 1024, u16::MAX] {
        let mut backlog = MockBus::new();
        backlog.fifo_count_override = Some(count);
        assert_eq!(dmp::read_packet(&mut backlog), Err(HalError::ProtocolError));
        assert_eq!(
            &*backlog.trace.borrow(),
            &[Operation::Read(0x3a, 1), Operation::Read(0x72, 2)]
        );
    }

    for (reg, error) in [
        (0x3a, HalError::BusNack),
        (0x72, HalError::Timeout),
        (0x74, HalError::Timeout),
    ] {
        let mut failed = MockBus::new();
        failed.fifo.extend(0..32);
        failed.fail_read = Some((reg, error));
        assert_eq!(dmp::read_packet(&mut failed), Err(error));
        // The driver must never retry or reset after a failed live transfer.
        assert!(!failed
            .trace
            .borrow()
            .iter()
            .any(|op| matches!(op, Operation::Write(_) | Operation::Delay(_))));
        assert_eq!(
            failed.trace.borrow().last(),
            Some(&Operation::Read(
                reg,
                match reg {
                    0x3a => 1,
                    0x72 => 2,
                    _ => 32,
                }
            ))
        );
    }
}

fn assert_restored(bus: &MockBus, dmp_enabled: bool) {
    for (reg, value) in [
        (0x6b, 1),
        (0x6c, 0),
        (0x19, 4),
        (0x1a, 2),
        (0x1b, 0x18),
        (0x1c, 0),
        (0x37, 0x80),
        (0x23, 0),
        (0x6a, if dmp_enabled { 0xc0 } else { 0 }),
        (0x38, if dmp_enabled { 2 } else { 0 }),
    ] {
        assert_eq!(bus.registers[reg], value, "register 0x{reg:02x}");
    }
    assert_eq!(bus.has_enabled_dmp(), dmp_enabled);
}

fn expected_vendor_biases(image: &[u8], face_down: bool) -> Vec<u8> {
    let mut patched = image.to_vec();
    // Independent fixed golden values from 0327's get_st_biases() Q16,
    // run_self_test() scale conversions, and dmp_set_*_bias() 64-bit shifts.
    // Raw regular capture: accel (20,-12,+/-2070), gyro (100,-60,25).
    patched[0x3d0..0x3dc].copy_from_slice(&[
        0xff, 0xff, 0x74, 0x29, 0x00, 0x00, 0x53, 0xe6, 0x00, 0x00, 0x22, 0xf5,
    ]);
    patched[0x294..0x2a0].copy_from_slice(&[
        0xff,
        0xb0,
        0x00,
        0x00,
        0x00,
        0x30,
        0x00,
        0x00,
        if face_down { 0xff } else { 0x00 },
        if face_down { 0xa8 } else { 0x58 },
        0x00,
        0x00,
    ]);
    patched
}

fn expected_gyro_only(image: &[u8]) -> Vec<u8> {
    let mut patched = expected_vendor_biases(image, false);
    patched[0x294..0x2a0].copy_from_slice(&image[0x294..0x2a0]);
    patched
}

#[test]
fn calibrated_initialization_matches_vendor_otp_trim_and_bias_bytes() {
    let image = test_image();
    let mut bus = MockBus::new();
    // Nonzero factory trim code 1 for every axis: 0.34 g and 25 dps responses.
    assert_eq!(bus.initialize_calibrated(&image), Ok(true));
    assert_restored(&bus, true);
    assert_eq!(
        &bus.memory[..IMAGE_BYTES],
        expected_vendor_biases(&image, false)
    );
    assert_eq!(bus.memory_writes, IMAGE_BYTES.div_ceil(16) + 4);
    let trace = bus.trace.borrow();
    let delays: Vec<_> = trace
        .iter()
        .filter_map(|event| match event {
            Operation::Delay(ms) => Some(*ms),
            _ => None,
        })
        .collect();
    assert_eq!(delays, [100, 50, 200, 15, 20, 50, 200, 15, 200, 50, 50, 50]);
    assert_eq!(
        trace
            .iter()
            .filter(|op| **op == Operation::Read(0x74, 12))
            .count(),
        100
    );
    let enable = trace
        .iter()
        .position(|op| *op == Operation::Write(vec![0x6a, 0xc0]))
        .unwrap();
    let last_memory_check = trace[..enable]
        .iter()
        .rposition(|op| *op == Operation::Read(0x6f, 12))
        .unwrap();
    assert!(last_memory_check < enable);
    assert_eq!(
        trace[last_memory_check - 1],
        Operation::Write(vec![0x6d, 0x02, 0x94])
    );
}

#[test]
fn zero_trim_fallback_and_face_down_gravity_are_supported() {
    let image = test_image();
    let mut fallback = MockBus::new();
    fallback.factory_trim = [0; 4];
    fallback.factory_revision = 0;
    fallback.product_id = 5; // vendor's normal-sensitivity fallback revision
    fallback.stimulated_packets = vec![[1044, 1012, 3094, 3375, -3335, 3300]; 50];
    assert_eq!(fallback.initialize_calibrated(&image), Ok(true));
    assert_eq!(
        &fallback.memory[..IMAGE_BYTES],
        expected_vendor_biases(&image, false)
    );

    let mut down = MockBus::new();
    down.regular_packets = vec![[20, -12, -2070, 100, -60, 25]; 50];
    down.stimulated_packets = vec![[716, 684, -1374, 3375, -3335, 3300]; 50];
    down.post_sample[2] = -16_560;
    assert_eq!(down.initialize_calibrated(&image), Ok(true));
    assert_eq!(
        &down.memory[..IMAGE_BYTES],
        expected_vendor_biases(&image, true)
    );
}

#[test]
fn stationary_tilt_writes_only_vendor_gyro_bias() {
    let image = test_image();
    // The observed tail angle -31.46 degrees gives raw accelerometer
    // Y = -sin(Roll) * 2048 and Z = cos(Roll) * 2048. The actual raw FIFO
    // self-test samples were not captured; use a synthetic stationary vector
    // at that angle with the existing independently verified gyro golden.
    // The side-facing case also exercises Z crossing zero under stimulus.
    for accel in [
        [0, 1069, 1747],
        [0, -1069, 1747],
        [2048, 0, -4],
        [0, 1069, -1747],
    ] {
        let mut bus = MockBus::new();
        bus.set_stationary_accel(accel);
        assert_eq!(
            bus.initialize_with_bias_status(&image),
            Ok(dmp::BiasCalibration::GyroOnly)
        );
        assert_restored(&bus, true);
        assert_eq!(&bus.memory[..IMAGE_BYTES], expected_gyro_only(&image));
        assert_eq!(bus.memory_writes, IMAGE_BYTES.div_ceil(16) + 3);
        let trace = bus.trace.borrow();
        let delays: Vec<_> = trace
            .iter()
            .filter_map(|operation| match operation {
                Operation::Delay(ms) => Some(*ms),
                _ => None,
            })
            .collect();
        assert_eq!(delays, [100, 50, 200, 15, 20, 50, 200, 15, 200, 50, 50, 50]);
    }

    let mut bus = MockBus::new();
    bus.set_stationary_accel([0, 1069, 1747]);
    assert_eq!(bus.initialize_calibrated(&image), Ok(false));
    assert_eq!(&bus.memory[..IMAGE_BYTES], expected_gyro_only(&image));

    let mut level = MockBus::new();
    assert_eq!(
        level.initialize_with_bias_status(&image),
        Ok(dmp::BiasCalibration::Both)
    );
    assert_eq!(
        &level.memory[..IMAGE_BYTES],
        expected_vendor_biases(&image, false)
    );

    // Exercise a synthetic raw chip bias corresponding to ~1.52 dps, the
    // magnitude observed during uncalibrated DMP startup. The orientation
    // matrix maps negative raw X to positive DMP X. This is an estimate from
    // telemetry, not a recorded self-test FIFO. The expected DMP word is
    // from the vendor's Q16 / sensitivity / GYRO_SF integer conversion.
    let mut drifting = MockBus::new();
    drifting.set_stationary_accel([0, 1069, 1747]);
    for packet in &mut drifting.regular_packets {
        packet[3..].copy_from_slice(&[-199, 0, 0]);
    }
    for packet in &mut drifting.stimulated_packets {
        packet[3..].copy_from_slice(&[3076, -3275, 3275]);
    }
    drifting.post_sample[3..].copy_from_slice(&[-25, 0, 0]);
    assert_eq!(
        drifting.initialize_with_bias_status(&image),
        Ok(dmp::BiasCalibration::GyroOnly)
    );
    let mut expected = image.clone();
    expected[0x3d0..0x3dc].copy_from_slice(&[0, 1, 0x16, 0x47, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(&drifting.memory[..IMAGE_BYTES], &expected);
}

fn assert_fallback(mut bus: MockBus, image: &[u8]) {
    assert_eq!(bus.initialize_calibrated(image), Ok(false));
    assert_restored(&bus, true);
    assert_eq!(&bus.memory[..IMAGE_BYTES], image);
    assert_eq!(bus.memory_writes, IMAGE_BYTES.div_ceil(16));
}

#[test]
fn neither_failed_sensor_test_may_write_any_bias() {
    let image = test_image();
    // A shift can pass the generic no-trim range and still fail the factory trim.
    let mut accel_fail = MockBus::new();
    for packet in &mut accel_fail.stimulated_packets {
        packet[0] = 1250;
    }
    assert_fallback(accel_fail, &image);

    let mut gyro_fail = MockBus::new();
    for packet in &mut gyro_fail.stimulated_packets {
        packet[4] = -1400;
    }
    assert_fallback(gyro_fail, &image);

    let mut fallback_fail = MockBus::new();
    fallback_fail.factory_trim = [0; 4];
    for packet in &mut fallback_fail.stimulated_packets {
        packet[1] = 300;
    }
    assert_fallback(fallback_fail, &image);

    let mut ignored_config = MockBus::new();
    ignored_config.corrupt_self_test_config = true;
    assert_fallback(ignored_config, &image);
}

#[test]
fn half_or_unknown_sensitivity_does_not_attempt_bias_calibration() {
    let image = test_image();
    for (revision, product) in [(1, 5), (3, 5), (7, 5), (0, 0), (0, 4)] {
        let mut bus = MockBus::new();
        bus.factory_revision = revision;
        bus.product_id = product;
        assert_eq!(bus.initialize_calibrated(&image), Ok(false));
        assert_restored(&bus, true);
        assert_eq!(&bus.memory[..IMAGE_BYTES], image);
        assert!(!bus
            .trace
            .borrow()
            .contains(&Operation::Write(vec![0x23, 0x78])));
    }
}

#[test]
fn absent_overflowed_or_out_of_window_captures_skip_bias() {
    let image = test_image();
    for count in [0, 1, 31, 65, 85] {
        let mut bus = MockBus::new();
        bus.regular_packets = vec![[20, -12, 2070, 100, -60, 25]; count];
        assert_fallback(bus, &image);
    }
    let mut overflow = MockBus::new();
    overflow.capture_overflow = true;
    assert_fallback(overflow, &image);
    let mut missing_stimulus = MockBus::new();
    missing_stimulus.stimulated_packets.clear();
    assert_fallback(missing_stimulus, &image);
}

#[test]
fn trailing_partial_capture_is_discarded_without_contaminating_bias() {
    let image = test_image();
    for trailing in 1..12 {
        let mut bus = MockBus::new();
        bus.set_stationary_accel([0, 1069, 1747]);
        bus.capture_partial = trailing;
        let diagnostics = bus.initialize_with_diagnostics(&image).unwrap();
        assert_eq!(diagnostics.bias, dmp::BiasCalibration::GyroOnly);
        assert_eq!(diagnostics.reason.code(), 1);
        assert_eq!(diagnostics.stage.code(), 5);
        for capture in [diagnostics.regular, diagnostics.stimulated] {
            let stats = capture.unwrap();
            assert_eq!(stats.fifo_bytes, 600 + trailing as u16);
            assert_eq!(stats.complete_packets, 50);
            assert_eq!(stats.samples_read, 50);
            assert_eq!(stats.trailing_bytes, trailing as u8);
        }
        assert_eq!(
            diagnostics.regular.unwrap().mean,
            [0, 1069, 1747, 100, -60, 25]
        );
        assert_eq!(&bus.memory[..IMAGE_BYTES], expected_gyro_only(&image));
        assert!(bus.fifo.is_empty());
        assert_restored(&bus, true);
    }
    let mut incomplete = MockBus::new();
    incomplete.regular_packets.clear();
    incomplete.capture_partial = 11;
    let diagnostics = incomplete.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(diagnostics.bias, dmp::BiasCalibration::None);
    assert_eq!(diagnostics.reason, dmp::BiasReason::FifoCount);
    assert_eq!(diagnostics.stage, dmp::BiasStage::Regular);
    assert_eq!(diagnostics.regular.unwrap().complete_packets, 0);
    assert_eq!(diagnostics.regular.unwrap().samples_read, 0);
    assert_eq!(&incomplete.memory[..IMAGE_BYTES], image);
}

#[test]
fn settling_wait_precedes_full_regular_capture_without_weakening_gravity_check() {
    let image = test_image();
    let mut settled = MockBus::new();
    // Rounded raw ±16 g gravity vector for the latest observed -39.59°.
    // This is synthetic, not a raw self-test capture from the vehicle.
    settled.set_stationary_accel([0, 1305, 1578]);
    settled.regular_settle_required_ms = 20;
    let diagnostics = settled.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(diagnostics.bias, dmp::BiasCalibration::GyroOnly);
    let regular = diagnostics.regular.unwrap();
    assert_eq!(regular.samples_read, 50);
    assert_eq!(regular.fifo_bytes, 600);
    assert_eq!(regular.gravity_bad_count, 0);
    assert_eq!(regular.gravity_min_sq, 1305_u32.pow(2) + 1578_u32.pow(2));
    assert_eq!(regular.gravity_max_sq, regular.gravity_min_sq);
    assert_eq!(regular.gravity_first_bad, None);
    assert_eq!(regular.gravity_last_bad, None);
    let stimulated = diagnostics.stimulated.unwrap();
    assert_eq!(stimulated.samples_read, 50);
    assert_eq!(stimulated.gravity_min_sq, 0);
    assert_eq!(stimulated.gravity_bad_count, 0);
    assert_eq!(&settled.memory[..IMAGE_BYTES], expected_gyro_only(&image));
    {
        let trace = settled.trace.borrow();
        let first_enable = trace
            .iter()
            .position(|op| *op == Operation::Write(vec![0x6a, 0x40]))
            .unwrap();
        assert_eq!(
            &trace[first_enable - 2..first_enable + 2],
            &[
                Operation::Read(0x1c, 1),
                Operation::Delay(20),
                Operation::Write(vec![0x6a, 0x40]),
                Operation::Write(vec![0x23, 0x78]),
            ]
        );
    }

    // A sensor that has not settled even after the new wait must still be
    // rejected. No outlier is ignored, even if all other frames are good.
    let mut unsettled = MockBus::new();
    unsettled.set_stationary_accel([0, 1305, 1578]);
    unsettled.regular_settle_required_ms = 25;
    let diagnostics = unsettled.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(diagnostics.bias, dmp::BiasCalibration::None);
    assert_eq!(diagnostics.reason, dmp::BiasReason::Gravity);
    assert_eq!(diagnostics.stage, dmp::BiasStage::Regular);
    let regular = diagnostics.regular.unwrap();
    assert_eq!(regular.samples_read, 50);
    assert_eq!(regular.gravity_bad_count, 1);
    assert_eq!(regular.gravity_first_bad, Some(0));
    assert_eq!(regular.gravity_last_bad, Some(0));
    assert_eq!(regular.gravity_max_sq, regular.gravity_min_sq * 64);
    assert!(diagnostics.stimulated.is_none());
    assert_eq!(&unsettled.memory[..IMAGE_BYTES], image);

    let mut later_outliers = MockBus::new();
    later_outliers.set_stationary_accel([0, 1305, 1578]);
    later_outliers.regular_packets[5][..3].copy_from_slice(&[0, 0, 1800]);
    later_outliers.regular_packets[47][..3].copy_from_slice(&[0, 0, 2300]);
    let diagnostics = later_outliers.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(diagnostics.reason, dmp::BiasReason::Gravity);
    let regular = diagnostics.regular.unwrap();
    assert_eq!(regular.gravity_bad_count, 2);
    assert_eq!(regular.gravity_first_bad, Some(5));
    assert_eq!(regular.gravity_last_bad, Some(47));
    assert_eq!(regular.gravity_min_sq, 1800_u32.pow(2));
    assert_eq!(regular.gravity_max_sq, 2300_u32.pow(2));
    assert_eq!(&later_outliers.memory[..IMAGE_BYTES], image);
}

#[test]
fn stimulated_z_crossing_zero_does_not_invalidate_valid_factory_response() {
    let image = test_image();
    let mut bus = MockBus::new();
    bus.set_stationary_accel([0, 0, -1940]);
    // Factory trim code 31 (~0.927 g) permits a 1970-count positive
    // stimulus at ±16 g, crossing Z through zero from a face-down pose.
    bus.factory_trim[2] = 0xe1;
    bus.factory_trim[3] = 0x17;
    for packet in &mut bus.stimulated_packets {
        packet[2] = 30;
    }
    let diagnostics = bus.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(diagnostics.bias, dmp::BiasCalibration::Both);
    assert_eq!(diagnostics.regular.unwrap().mean[2], -1940);
    assert_eq!(diagnostics.stimulated.unwrap().mean[2], 30);
    assert_eq!(diagnostics.accel_failed, 0);
    assert_eq!(diagnostics.gyro_failed, 0);
    assert_restored(&bus, true);
}

fn moderately_biased_tilt() -> MockBus {
    let mut bus = MockBus::new();
    bus.set_stationary_accel([0, 1069, 1747]);
    for packet in &mut bus.regular_packets {
        packet[3..].copy_from_slice(&[420, -340, 0]);
    }
    for packet in &mut bus.stimulated_packets {
        packet[3..].copy_from_slice(&[3695, -3615, 3275]);
    }
    bus.post_sample[3..].copy_from_slice(&[53, -43, 0]);
    bus
}

#[test]
fn bounded_moderate_gyro_offsets_require_stable_gravity_and_gyro() {
    let image = test_image();
    let mut bus = moderately_biased_tilt();
    let diagnostics = bus.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(diagnostics.bias, dmp::BiasCalibration::GyroOnly);
    assert_eq!(diagnostics.regular.unwrap().mean[3..], [420, -340, 0]);
    assert_eq!(diagnostics.restored.unwrap()[3..], [53, -43, 0]);
    assert_eq!(&bus.memory[0x294..0x2a0], &image[0x294..0x2a0]);
    assert_ne!(&bus.memory[0x3d0..0x3dc], &image[0x3d0..0x3dc]);

    let mut moving = moderately_biased_tilt();
    moving.post_sample[0] += 500; // ~0.03 g: exceeds the tighter moving check
    let diagnostics = moving.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(diagnostics.bias, dmp::BiasCalibration::None);
    assert_eq!(diagnostics.reason, dmp::BiasReason::RestoreMotion);
    assert_eq!(&moving.memory[..IMAGE_BYTES], image);

    let mut excessive = moderately_biased_tilt();
    for sample in &mut excessive.regular_packets {
        sample[3] = 530; // >4 dps throughout the capture
    }
    let diagnostics = excessive.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(diagnostics.bias, dmp::BiasCalibration::None);
    assert_eq!(diagnostics.reason, dmp::BiasReason::GyroRange);
    assert_eq!(diagnostics.stage, dmp::BiasStage::Regular);
    assert_eq!(&excessive.memory[..IMAGE_BYTES], image);
}

#[test]
fn diagnostics_distinguish_capture_revision_and_factory_fallbacks() {
    let image = test_image();
    let mut revision = MockBus::new();
    revision.factory_revision = 1;
    let status = revision.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(status.reason, dmp::BiasReason::HalfSensitivity);
    assert_eq!(status.stage, dmp::BiasStage::Revision);
    assert_eq!(status.revision, 1);
    assert_eq!(status.regular, None);

    let mut config = MockBus::new();
    config.corrupt_self_test_config = true;
    let status = config.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(status.reason, dmp::BiasReason::CaptureConfig);
    assert_eq!(status.stage, dmp::BiasStage::Regular);

    let mut overflow = MockBus::new();
    overflow.capture_overflow = true;
    let status = overflow.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(status.reason, dmp::BiasReason::FifoOverflow);
    assert_eq!(status.stage, dmp::BiasStage::Regular);

    let mut failed = MockBus::new();
    for packet in &mut failed.stimulated_packets {
        packet[0] = 1250;
        packet[4] = -1400;
    }
    let status = failed.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(status.reason, dmp::BiasReason::SelfTestFailed);
    assert_eq!(status.stage, dmp::BiasStage::Factory);
    assert_eq!(status.accel_failed, 1);
    assert_eq!(status.gyro_failed, 2);
    assert_eq!(&failed.memory[..IMAGE_BYTES], image);
}

#[test]
fn motion_inconsistent_self_test_or_post_test_pose_change_never_writes_biases() {
    let image = test_image();
    let mut side = MockBus::new();
    side.regular_packets = vec![[2048, 0, 0, 0, 0, 0]; 50];
    assert_fallback(side, &image);

    let mut tilted = MockBus::new();
    tilted.regular_packets = vec![[200, 0, 2038, 0, 0, 0]; 50];
    assert_fallback(tilted, &image);

    let mut yawing = MockBus::new();
    yawing.regular_packets = vec![[20, -12, 2070, 0, 0, 300]; 50];
    assert_fallback(yawing, &image);

    let mut varying = MockBus::new();
    varying.regular_packets[0][0] = -50;
    varying.regular_packets[49][0] = 50;
    assert_fallback(varying, &image);

    let mut stimulus_motion = MockBus::new();
    stimulus_motion.stimulated_packets[0][4] -= 250;
    assert_fallback(stimulus_motion, &image);

    let mut changed_pose = MockBus::new();
    changed_pose.post_sample = [16_384, 0, 0, 0, 0, 0];
    assert_fallback(changed_pose, &image);

    // A saturating/invalid gyro sample must be rejected without a fixed-width
    // arithmetic overflow after the board's normal ranges have been restored.
    let mut changed_velocity = MockBus::new();
    changed_velocity.post_sample[3] = i16::MIN;
    assert_fallback(changed_velocity, &image);

    let mut wrong_sign = MockBus::new();
    for packet in &mut wrong_sign.stimulated_packets {
        packet[2] = -100;
    }
    assert_fallback(wrong_sign, &image);
}

#[test]
fn tilted_motion_or_out_of_range_gravity_never_writes_biases() {
    let image = test_image();
    for accel in [[1200, 0, 0], [1800, 0, 1800]] {
        let mut bus = MockBus::new();
        bus.set_stationary_accel(accel);
        assert_fallback(bus, &image);
    }

    let mut rotating = MockBus::new();
    rotating.set_stationary_accel([0, 1069, 1747]);
    for packet in &mut rotating.regular_packets {
        packet[3] = 300;
    }
    for packet in &mut rotating.stimulated_packets {
        packet[3] = 3575;
    }
    assert_fallback(rotating, &image);

    let mut varying = MockBus::new();
    varying.set_stationary_accel([0, 1069, 1747]);
    varying.regular_packets[0][0] = -50;
    varying.regular_packets[49][0] = 50;
    assert_fallback(varying, &image);

    let mut changed_pose = MockBus::new();
    changed_pose.set_stationary_accel([0, 1069, 1747]);
    changed_pose.post_sample[1] += 700;
    assert_fallback(changed_pose, &image);

    let mut invalid_post_norm = MockBus::new();
    invalid_post_norm.set_stationary_accel([0, 1100, 1900]);
    invalid_post_norm.post_sample[1] += 400;
    invalid_post_norm.post_sample[2] += 400;
    assert_fallback(invalid_post_norm, &image);
}

#[test]
fn tilted_bias_readback_failure_does_not_enable_dmp() {
    let image = test_image();
    let mut bus = MockBus::new();
    bus.set_stationary_accel([0, 1069, 1747]);
    bus.fail_bias_read = true;
    assert_eq!(
        bus.initialize_with_bias_status(&image),
        Err(HalError::Timeout)
    );
    assert!(!bus.has_enabled_dmp());

    let mut corrupt = MockBus::new();
    corrupt.set_stationary_accel([0, 1069, 1747]);
    corrupt.corrupt_bias_read = true;
    assert_eq!(
        corrupt.initialize_with_bias_status(&image),
        Err(HalError::ProtocolError)
    );
    assert!(!corrupt.has_enabled_dmp());
}

#[test]
fn self_test_io_failure_restores_configuration_but_does_not_enable_dmp() {
    let image = test_image();
    for reg in [0x06, 0x74, 0x0d, 0x3b] {
        let mut bus = MockBus::new();
        bus.fail_read = Some((reg, HalError::Timeout));
        assert_eq!(bus.initialize_calibrated(&image), Err(HalError::Timeout));
        assert_restored(&bus, false);
        assert_eq!(&bus.memory[..IMAGE_BYTES], image);
    }

    let mut restore_failed = MockBus::new();
    restore_failed.fail_restore_read = true;
    assert_eq!(
        restore_failed.initialize_calibrated(&image),
        Err(HalError::BusNack)
    );
    assert!(!restore_failed.has_enabled_dmp());

    let mut readback_failed = MockBus::new();
    readback_failed.fail_bias_read = true;
    assert_eq!(
        readback_failed.initialize_calibrated(&image),
        Err(HalError::Timeout)
    );
    assert!(!readback_failed.has_enabled_dmp());

    let mut readback_corrupt = MockBus::new();
    readback_corrupt.corrupt_bias_read = true;
    assert_eq!(
        readback_corrupt.initialize_calibrated(&image),
        Err(HalError::ProtocolError)
    );
    assert!(!readback_corrupt.has_enabled_dmp());
}

#[test]
fn latest_packet_drains_multi_packet_overlap_and_resets_half_full_fifo() {
    let mut bus = MockBus::new();
    assert_eq!(dmp::read_latest_packet(&mut bus), Ok(None));
    // Two complete 32-byte packets + 10 partial trailing bytes: returns the newest packet.
    bus.fifo.extend(0..74);
    let second = core::array::from_fn(|i| 32 + i as u8);
    assert_eq!(dmp::read_latest_packet(&mut bus), Ok(Some(second)));
    assert_eq!(bus.fifo.len(), 10);

    // Half-full FIFO (> 512 bytes) triggers a non-destructive FIFO reset.
    let mut overflow = MockBus::new();
    overflow.fifo_count_override = Some(544);
    assert_eq!(
        dmp::read_latest_packet(&mut overflow),
        Err(HalError::ProtocolError)
    );
    assert!(overflow
        .trace
        .borrow()
        .contains(&Operation::Write(vec![0x6a, 0x84])));
    assert_eq!(overflow.registers[0x6a], 0xc0);

    // Stationary physical YB-BST01 MPU6050 Z-axis zero-g offset (~1848 counts
    // at ±16 g, gravity2 = 3_415_104) must calibrate biases at boot rather
    // than failing with BiasReason::Gravity.
    let image = test_image();
    let mut physical_offset = MockBus::new();
    physical_offset.set_stationary_accel([0, 0, 1848]);
    let diag = physical_offset.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(diag.bias, dmp::BiasCalibration::Both);
    assert_eq!(diag.regular.unwrap().gravity_bad_count, 0);
}

#[test]
fn handheld_gyro_only_calibrates_under_upright_tremor_without_baking_tilt_into_accel_bias() {
    let image = test_image();
    let mut handheld = MockBus::new();
    // Simulate physical YB-BST01 held steady upright by hand: Z ≈ 1859 counts at ±16 g,
    // ~3° hand-held forward tilt (Y ≈ 97 counts), +1.5 dps X gyro zero bias
    // (~197 counts at ±250 dps), plus ±80 accel / ±125 gyro micro-tremor
    // (160 / 250 p2p) that fails workbench initialize_with_diagnostics (82 / 196 limit).
    handheld.set_stationary_accel([15, 97, 1859]);
    for (idx, packet) in handheld.regular_packets.iter_mut().enumerate() {
        let wave = if idx % 2 == 0 { 1 } else { -1 };
        packet[0] += 70 * wave;
        packet[1] -= 65 * wave;
        packet[2] += 80 * wave; // dips to 1779 (< 1815 workbench floor)
        packet[3] = 197 + 125 * wave; // 250 p2p > 196 workbench limit, <= 280 handheld limit
        packet[4] = -85 - 115 * wave;
        packet[5] = 40 + 105 * wave;
    }
    for (idx, packet) in handheld.stimulated_packets.iter_mut().enumerate() {
        let wave = if idx % 2 == 0 { 1 } else { -1 };
        packet[0] += 65 * wave;
        packet[1] -= 60 * wave;
        packet[2] += 70 * wave;
        packet[3] = 197 + 3275 + 120 * wave;
        packet[4] = -85 - 3275 - 110 * wave;
        packet[5] = 40 + 3275 + 100 * wave;
    }
    // Post-restore instantaneous sample with hand-held tilt + +1.18 dps micro-tremor delta.
    handheld.post_sample = [15 * 8 + 700, 97 * 8 - 600, 1859 * 8 + 800, 44, -25, 18];

    // Strict workbench calibration rejects this tremor with Motion/Gravity,
    // whereas handheld gyro-only mode calibrates GyroOnly and never touches accel bias!
    let mut strict = MockBus::new();
    strict.regular_packets = handheld.regular_packets.clone();
    strict.stimulated_packets = handheld.stimulated_packets.clone();
    strict.post_sample = handheld.post_sample;
    let strict_diag = strict.initialize_with_diagnostics(&image).unwrap();
    assert_eq!(strict_diag.bias, dmp::BiasCalibration::None);

    let diag = handheld
        .initialize_gyro_bias_with_diagnostics(&image)
        .unwrap();
    assert_eq!(diag.bias, dmp::BiasCalibration::GyroOnly);
    assert_eq!(diag.stage, dmp::BiasStage::Applied);
    assert_eq!(diag.reason, dmp::BiasReason::GyroOnly);
    // DMP accel bias region (0x294..0x2a0) MUST remain untouched even when level!
    assert_eq!(&handheld.memory[0x294..0x2a0], &image[0x294..0x2a0]);
    assert_ne!(&handheld.memory[0x3d0..0x3dc], &image[0x3d0..0x3dc]);

    // A power-switch flip jolt (±380 gyro = 760 p2p ≈ 5.8 dps) MUST be rejected
    // with BiasReason::Motion so switch-flip angular velocity is never written
    // into D_EXT_GYRO_BIAS (which would later snap Roll when DMP_FEATURE_GYRO_CAL
    // fires after 8 seconds of quiet balance).
    let mut switch_flip = MockBus::new();
    switch_flip.set_stationary_accel([15, 97, 1859]);
    for (idx, packet) in switch_flip.regular_packets.iter_mut().enumerate() {
        let wave = if idx % 2 == 0 { 1 } else { -1 };
        packet[3] = 197 + 380 * wave;
    }
    let flip_diag = switch_flip
        .initialize_gyro_bias_with_diagnostics(&image)
        .unwrap();
    assert_eq!(flip_diag.bias, dmp::BiasCalibration::None);
    assert_eq!(flip_diag.reason, dmp::BiasReason::Motion);
    assert_eq!(&switch_flip.memory[..IMAGE_BYTES], image);

    // Even a dead-flat horizontal workbench car in handheld_gyro_only mode
    // writes GyroOnly (never accel bias).
    let mut flat = MockBus::new();
    let flat_diag = flat.initialize_gyro_bias_with_diagnostics(&image).unwrap();
    assert_eq!(flat_diag.bias, dmp::BiasCalibration::GyroOnly);
    assert_eq!(&flat.memory[0x294..0x2a0], &image[0x294..0x2a0]);
    assert_ne!(&flat.memory[0x3d0..0x3dc], &image[0x3d0..0x3dc]);

    // Unsettled ±2 g scale outlier and > 4 dps sustained rotation are still rejected!
    let mut outlier = MockBus::new();
    outlier.regular_packets[0] = [0, 8552, 13976, 0, 0, 0];
    let out_diag = outlier
        .initialize_gyro_bias_with_diagnostics(&image)
        .unwrap();
    assert_eq!(out_diag.bias, dmp::BiasCalibration::None);
    assert_eq!(out_diag.stage, dmp::BiasStage::Regular);
    assert_eq!(out_diag.reason, dmp::BiasReason::Gravity);
    assert_eq!(out_diag.regular.unwrap().gravity_bad_count, 1);

    let mut spinning = MockBus::new();
    for p in &mut spinning.regular_packets {
        p[3] = 600; // > 4 dps
    }
    let spin_diag = spinning
        .initialize_gyro_bias_with_diagnostics(&image)
        .unwrap();
    assert_eq!(spin_diag.bias, dmp::BiasCalibration::None);
    assert_eq!(spin_diag.reason, dmp::BiasReason::GyroRange);

    // Upright handheld mode writes BOTH gyro & accel biases when held near
    // vertical (~5.5° CG lean: Y = -196 counts at ±16 g), while falling back
    // to GyroOnly when resting on the -31.46° tail stand (Y = 1069 counts).
    let mut upright = MockBus::new();
    upright.set_stationary_accel([20, -196, 2020]);
    let up_diag = upright.initialize_upright_with_diagnostics(&image).unwrap();
    assert_eq!(up_diag.bias, dmp::BiasCalibration::Both);
    assert_ne!(&upright.memory[0x294..0x2a0], &image[0x294..0x2a0]);
    assert_ne!(&upright.memory[0x3d0..0x3dc], &image[0x3d0..0x3dc]);

    let mut tail = MockBus::new();
    tail.set_stationary_accel([0, 1069, 1747]);
    let tail_diag = tail.initialize_upright_with_diagnostics(&image).unwrap();
    assert_eq!(tail_diag.bias, dmp::BiasCalibration::GyroOnly);
    assert_eq!(&tail.memory[0x294..0x2a0], &image[0x294..0x2a0]);
    assert_ne!(&tail.memory[0x3d0..0x3dc], &image[0x3d0..0x3dc]);
}
