//! Chip-agnostic MPU6050 Digital Motion Processor (DMP) firmware loader,
//! FIFO packet reader, and startup bias self-test transport.
//!
//! The caller supplies the verified, already configured vendor image. The
//! original driver uses sixteen-byte bank-bounded writes, a 0x0400 entry
//! address, a 200 Hz sensor sample rate and a 100 Hz, 32-byte DMP FIFO.

use gienah_hal::{HalError, I2cBus};

#[path = "mpu6050_dmp_bias.rs"]
mod bias;

/// Verified startup biases written into the DMP image before it is enabled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BiasCalibration {
    None,
    GyroOnly,
    Both,
}

/// Stage numbers used by the compact board startup diagnostic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum BiasStage {
    Revision = 0,
    Regular = 1,
    Stimulated = 2,
    Factory = 3,
    Restore = 4,
    Applied = 5,
}

impl BiasStage {
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// Stable codes for successful bias writes and safe, non-I/O fallbacks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum BiasReason {
    Both = 0,
    GyroOnly = 1,
    RevisionUnsupported = 2,
    HalfSensitivity = 3,
    CaptureConfig = 4,
    FifoOverflow = 5,
    FifoCount = 6,
    Saturated = 7,
    Gravity = 8,
    Motion = 9,
    GyroRange = 10,
    SelfTestFailed = 11,
    RestoreMotion = 12,
    RestoreGravity = 13,
    RestoreGyroRange = 14,
}

impl BiasReason {
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// Raw ±16 g / ±250 dps capture, in chip X/Y/Z accel then X/Y/Z gyro order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BiasCaptureStats {
    pub fifo_bytes: u16,
    pub complete_packets: u16,
    pub trailing_bytes: u8,
    pub samples_read: u8,
    pub min: [i16; 6],
    pub max: [i16; 6],
    pub mean: [i16; 6],
    // Gravity norm squared in raw ±16 g ADC counts, regular capture only.
    // Stimulus changes the acceleration vector, so its norm is not checked.
    pub gravity_min_sq: u32,
    pub gravity_max_sq: u32,
    pub gravity_bad_count: u8,
    pub gravity_first_bad: Option<u8>, // zero-based sample index
    pub gravity_last_bad: Option<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BiasDiagnostics {
    pub bias: BiasCalibration,
    pub reason: BiasReason,
    pub stage: BiasStage,
    pub revision: u8,
    pub product_id: Option<u8>, // low nibble, only read for revision zero
    pub regular: Option<BiasCaptureStats>,
    pub stimulated: Option<BiasCaptureStats>,
    pub restored: Option<[i16; 6]>, // normal ±2 g / ±2000 dps raw registers
    pub accel_failed: u8,           // XYZ factory self-test failure bits
    pub gyro_failed: u8,
}

impl BiasDiagnostics {
    const fn new() -> Self {
        Self {
            bias: BiasCalibration::None,
            reason: BiasReason::RevisionUnsupported,
            stage: BiasStage::Revision,
            revision: 0,
            product_id: None,
            regular: None,
            stimulated: None,
            restored: None,
            accel_failed: 0,
            gyro_failed: 0,
        }
    }
}

const MPU_ADDR: u8 = 0x68;
const WHO_AM_I: u8 = 0x75;
const PWR_MGMT_1: u8 = 0x6b;
const PWR_MGMT_2: u8 = 0x6c;
const GYRO_CONFIG: u8 = 0x1b;
const ACCEL_CONFIG: u8 = 0x1c;
const SMPLRT_DIV: u8 = 0x19;
const CONFIG: u8 = 0x1a;
const INT_PIN_CFG: u8 = 0x37;
const INT_ENABLE: u8 = 0x38;
const INT_STATUS: u8 = 0x3a;
const FIFO_EN: u8 = 0x23;
const USER_CTRL: u8 = 0x6a;
const BANK_SEL: u8 = 0x6d;
const MEM_R_W: u8 = 0x6f;
const PRGM_START_H: u8 = 0x70;
const FIFO_COUNT_H: u8 = 0x72;
const FIFO_R_W: u8 = 0x74;

const IMAGE_BYTES: usize = 3062;
const BANK_BYTES: usize = 256;
const LOAD_CHUNK: usize = 16;
const PACKET_BYTES: usize = 32;
const FIFO_OVERFLOW: u8 = 0x10;
const DMP_FIFO_RESET: u8 = 0x0c;
const DMP_FIFO_ENABLE: u8 = 0xc0;
const DMP_INT_ENABLE: u8 = 0x02;
const _: () = assert!(BANK_BYTES % LOAD_CHUNK == 0);

// Register, final value, and readback mask (ignore reserved/self-clearing bits).
const SENSOR_CONFIG: [(u8, u8, u8); 8] = [
    (PWR_MGMT_1, 0x01, 0xef),   // PLL with X-axis gyro
    (PWR_MGMT_2, 0x00, 0xff),   // all axes enabled
    (GYRO_CONFIG, 0x18, 0xf8),  // ±2000 °/s
    (ACCEL_CONFIG, 0x00, 0xf8), // ±2 g
    (SMPLRT_DIV, 0x04, 0xff),   // 1 kHz / 5 = 200 Hz
    (CONFIG, 0x02, 0x3f),       // vendor low-pass setting
    (INT_PIN_CFG, 0x80, 0xfe),  // active-low pulse, no bypass
    (FIFO_EN, 0x00, 0xff),      // FIFO contains DMP packets only
];

fn write_reg(bus: &mut dyn I2cBus, reg: u8, value: u8) -> Result<(), HalError> {
    bus.write(MPU_ADDR, &[reg, value])
}

fn read_reg(bus: &mut dyn I2cBus, reg: u8) -> Result<u8, HalError> {
    let mut value = [0u8];
    bus.write_read(MPU_ADDR, &[reg], &mut value)?;
    Ok(value[0])
}

fn verify_reg(bus: &mut dyn I2cBus, reg: u8, expected: u8, mask: u8) -> Result<(), HalError> {
    if read_reg(bus, reg)? & mask != expected & mask {
        return Err(HalError::ProtocolError);
    }
    Ok(())
}

fn select_memory(bus: &mut dyn I2cBus, offset: usize) -> Result<(), HalError> {
    bus.write(
        MPU_ADDR,
        &[
            BANK_SEL,
            (offset / BANK_BYTES) as u8,
            (offset % BANK_BYTES) as u8,
        ],
    )
}

fn write_memory(bus: &mut dyn I2cBus, offset: usize, bytes: &[u8]) -> Result<(), HalError> {
    if bytes.is_empty()
        || bytes.len() > LOAD_CHUNK
        || offset >= IMAGE_BYTES
        || bytes.len() > IMAGE_BYTES - offset
        || bytes.len() > BANK_BYTES - offset % BANK_BYTES
    {
        return Err(HalError::ProtocolError);
    }
    let mut write = [0u8; LOAD_CHUNK + 1];
    write[0] = MEM_R_W;
    let mut verify = [0u8; LOAD_CHUNK];
    select_memory(bus, offset)?;
    write[1..1 + bytes.len()].copy_from_slice(bytes);
    bus.write(MPU_ADDR, &write[..1 + bytes.len()])?;

    // MEM_R_W auto-increments. Restore both bank and address before readback.
    select_memory(bus, offset)?;
    bus.write_read(MPU_ADDR, &[MEM_R_W], &mut verify[..bytes.len()])?;
    if &verify[..bytes.len()] != bytes {
        return Err(HalError::ProtocolError);
    }
    Ok(())
}

fn upload(bus: &mut dyn I2cBus, image: &[u8]) -> Result<(), HalError> {
    // LOAD_CHUNK divides BANK_BYTES, and chunks start at address zero.
    // The final partial chunk also stays within a bank.
    for (index, chunk) in image.chunks(LOAD_CHUNK).enumerate() {
        write_memory(bus, index * LOAD_CHUNK, chunk)?;
    }

    let entry = [0x04, 0x00];
    bus.write(MPU_ADDR, &[PRGM_START_H, entry[0], entry[1]])?;
    let mut readback = [0u8; 2];
    bus.write_read(MPU_ADDR, &[PRGM_START_H], &mut readback)?;
    if readback != entry {
        return Err(HalError::ProtocolError);
    }
    Ok(())
}

fn prepare(
    bus: &mut dyn I2cBus,
    image: &[u8],
    delay_ms: &mut impl FnMut(u32),
) -> Result<(), HalError> {
    if image.len() != IMAGE_BYTES {
        return Err(HalError::Unsupported);
    }

    write_reg(bus, PWR_MGMT_1, 0x80)?;
    delay_ms(100);
    write_reg(bus, PWR_MGMT_1, 0x00)?;
    if read_reg(bus, WHO_AM_I)? != MPU_ADDR {
        return Err(HalError::Unsupported);
    }
    configure_sensor(bus, delay_ms)?;
    upload(bus, image)
}

fn configure_sensor(bus: &mut dyn I2cBus, delay_ms: &mut impl FnMut(u32)) -> Result<(), HalError> {
    // No raw sensor/interrupt stream while the DMP is being configured.
    write_reg(bus, INT_ENABLE, 0)?;
    write_reg(bus, FIFO_EN, 0)?;
    write_reg(bus, USER_CTRL, 0)?;
    for (reg, value, _) in SENSOR_CONFIG {
        write_reg(bus, reg, value)?;
    }
    // The vendor's mpu_set_sensors() waits 50 ms after enabling the axes.
    delay_ms(50);
    for (reg, value, mask) in SENSOR_CONFIG {
        verify_reg(bus, reg, value, mask)?;
    }
    Ok(())
}

fn enable_dmp(bus: &mut dyn I2cBus, delay_ms: &mut impl FnMut(u32)) -> Result<(), HalError> {
    // inv_mpu.c: mpu_reset_fifo() when DMP is selected. Keep the raw
    // FIFO sources disabled and leave the I2C master/bypass disabled.
    write_reg(bus, INT_ENABLE, 0)?;
    write_reg(bus, FIFO_EN, 0)?;
    write_reg(bus, USER_CTRL, 0)?;
    write_reg(bus, USER_CTRL, DMP_FIFO_RESET)?;
    delay_ms(50);
    write_reg(bus, USER_CTRL, DMP_FIFO_ENABLE)?;
    write_reg(bus, INT_ENABLE, DMP_INT_ENABLE)?;
    write_reg(bus, FIFO_EN, 0)?;
    verify_reg(bus, USER_CTRL, DMP_FIFO_ENABLE, 0xf0)?;
    verify_reg(bus, INT_ENABLE, DMP_INT_ENABLE, 0xfb)?;
    verify_reg(bus, FIFO_EN, 0, 0xff)?;
    Ok(())
}

/// Reset, upload and start the preconfigured DMP image without running the
/// startup factory bias self-test.
///
/// Keep the motors inactive while initializing, and service the FIFO promptly
/// after this function succeeds. The delay runs before the scheduler/watchdog.
pub fn initialize(
    bus: &mut dyn I2cBus,
    image: &[u8],
    mut delay_ms: impl FnMut(u32),
) -> Result<(), HalError> {
    prepare(bus, image, &mut delay_ms)?;
    enable_dmp(bus, &mut delay_ms)
}

/// Compatibility wrapper: true means both verified biases were written.
pub fn initialize_calibrated(
    bus: &mut dyn I2cBus,
    image: &[u8],
    delay_ms: impl FnMut(u32),
) -> Result<bool, HalError> {
    initialize_with_bias_status(bus, image, delay_ms).map(|status| status == BiasCalibration::Both)
}

/// Perform the startup self-test before enabling the DMP. A motionless tilted
/// board can receive a gyro bias without writing its gravity projection as
/// accelerometer bias. Only a near-horizontal board can receive both biases.
pub fn initialize_with_bias_status(
    bus: &mut dyn I2cBus,
    image: &[u8],
    delay_ms: impl FnMut(u32),
) -> Result<BiasCalibration, HalError> {
    initialize_with_diagnostics(bus, image, delay_ms).map(|diagnostics| diagnostics.bias)
}

/// Identical startup with compact reasons and raw sample statistics. I/O or
/// register/readback failures still prevent enabling the DMP; a rejected
/// calibration capture permits automatic DMP calibration as before.
pub fn initialize_with_diagnostics(
    bus: &mut dyn I2cBus,
    image: &[u8],
    mut delay_ms: impl FnMut(u32),
) -> Result<BiasDiagnostics, HalError> {
    prepare(bus, image, &mut delay_ms)?;
    let diagnostics = bias::run_self_test(bus, &mut delay_ms, bias::BiasMode::Workbench)?;
    enable_dmp(bus, &mut delay_ms)?;
    Ok(diagnostics)
}

/// Handheld-tolerant gyro-only startup bias calibration for self-balancing
/// vehicles powered on while held upright by hand.
///
/// Relaxes workbench peak-to-peak tremor gates (~0.20 g / ~8 dps) so stationary
/// gyro zero offset is calibrated reliably under natural hand-held micro-tremor
/// while never writing accelerometer bias (`BiasCalibration::GyroOnly`),
/// preventing any initial hand-held tilt from shifting vertical zero.
pub fn initialize_gyro_bias_with_diagnostics(
    bus: &mut dyn I2cBus,
    image: &[u8],
    mut delay_ms: impl FnMut(u32),
) -> Result<BiasDiagnostics, HalError> {
    prepare(bus, image, &mut delay_ms)?;
    let diagnostics = bias::run_self_test(bus, &mut delay_ms, bias::BiasMode::HandheldGyroOnly)?;
    enable_dmp(bus, &mut delay_ms)?;
    Ok(diagnostics)
}

/// Upright-handheld DMP startup bias calibration matching official 0327
/// `run_self_test()`: writes both gyro and accelerometer biases
/// (`BiasCalibration::Both`) when the vehicle is powered on held near vertical
/// (`~±14°` Roll, `~±12°` Pitch), while falling back safely to
/// `BiasCalibration::GyroOnly` if powered on resting on its `-31.46°` tail stand.
pub fn initialize_upright_with_diagnostics(
    bus: &mut dyn I2cBus,
    image: &[u8],
    mut delay_ms: impl FnMut(u32),
) -> Result<BiasDiagnostics, HalError> {
    prepare(bus, image, &mut delay_ms)?;
    let diagnostics = bias::run_self_test(bus, &mut delay_ms, bias::BiasMode::HandheldUpright)?;
    enable_dmp(bus, &mut delay_ms)?;
    Ok(diagnostics)
}

/// Read at most one complete DMP FIFO packet.
///
/// A 5 ms caller should see zero or one complete packet at 100 Hz. A
/// partially written next packet is allowed, but two complete queued packets
/// indicate the control loop is falling behind. Never drain stale packets,
/// reset the DMP or retry from inside a live control step. An error may imply
/// broken FIFO packet alignment; the board must prohibit motor output until
/// the stream is safely reinitialized.
pub fn read_packet(bus: &mut dyn I2cBus) -> Result<Option<[u8; 32]>, HalError> {
    if read_reg(bus, INT_STATUS)? & FIFO_OVERFLOW != 0 {
        return Err(HalError::ProtocolError);
    }

    let mut fifo_count = [0u8; 2];
    bus.write_read(MPU_ADDR, &[FIFO_COUNT_H], &mut fifo_count)?;
    let count = usize::from(u16::from_be_bytes(fifo_count));
    if count < PACKET_BYTES {
        return Ok(None);
    }
    if count >= 2 * PACKET_BYTES {
        return Err(HalError::ProtocolError);
    }

    // 32 bytes + register/address/repeated start is below one millisecond
    // of bus time at 400 kHz. The HAL bounds each transaction separately.
    let mut packet = [0u8; PACKET_BYTES];
    bus.write_read(MPU_ADDR, &[FIFO_R_W], &mut packet)?;
    Ok(Some(packet))
}

/// Clear the FIFO read/write pointers while keeping the DMP processor and
/// its converged quaternion running (MPU6050 RM 4.29: FIFO_RST while FIFO_EN=0).
pub fn reset_fifo(bus: &mut dyn I2cBus) -> Result<(), HalError> {
    write_reg(bus, USER_CTRL, 0x80)?;
    write_reg(bus, USER_CTRL, 0x84)?;
    write_reg(bus, USER_CTRL, DMP_FIFO_ENABLE)?;
    let _ = read_reg(bus, INT_STATUS);
    Ok(())
}

/// Poll the 100 Hz DMP stream and return the newest complete 32-byte packet.
/// Matches official inv_mpu.c by avoiding an extra INT_STATUS read on every
/// idle poll unless the FIFO exceeds half capacity, and drains multi-packet
/// overlaps rather than faulting on a two-packet boundary.
pub fn read_latest_packet(bus: &mut dyn I2cBus) -> Result<Option<[u8; 32]>, HalError> {
    let mut fifo_count = [0u8; 2];
    bus.write_read(MPU_ADDR, &[FIFO_COUNT_H], &mut fifo_count)?;
    let count = usize::from(u16::from_be_bytes(fifo_count));
    if count < PACKET_BYTES {
        return Ok(None);
    }
    if count > 512 {
        let _ = reset_fifo(bus);
        return Err(HalError::ProtocolError);
    }
    let packets = (count / PACKET_BYTES).min(16);
    let mut packet = [0u8; PACKET_BYTES];
    for _ in 0..packets {
        bus.write_read(MPU_ADDR, &[FIFO_R_W], &mut packet)?;
    }
    Ok(Some(packet))
}
