//! MPU6050 six-axis motion sensor, using its 7-bit I²C address (0x68/0x69).
//!
//! Default polling configuration: 50 Hz, ~20 Hz low-pass filter, ±2 g,
//! ±2000 °/s. See the InvenSense register map RM-MPU-6000A-00, rev. 4.0,
//! sections 4.2–4.5, 4.18–4.20, 4.29–4.31 and 4.34.

use gienah_hal::{HalError, I2cBus};

const WHO_AM_I: u8 = 0x75;
const WHO_AM_I_VALUE: u8 = 0x68;
const PWR_MGMT_1: u8 = 0x6b;
const PWR_MGMT_2: u8 = 0x6c;
const SMPLRT_DIV: u8 = 0x19;
const CONFIG: u8 = 0x1a;
const GYRO_CONFIG: u8 = 0x1b;
const ACCEL_CONFIG: u8 = 0x1c;
const FIFO_EN: u8 = 0x23;
const INT_PIN_CFG: u8 = 0x37;
const INT_ENABLE: u8 = 0x38;
const INT_STATUS: u8 = 0x3a;
const DATA_READY: u8 = 1;
const USER_CTRL: u8 = 0x6a;
const ACCEL_XOUT_H: u8 = 0x3b;

// (Register, value, readback mask). Reserved and self-clearing bits are
// excluded from readback checks. All six axes and the temperature sensor
// are enabled; FIFO and interrupt-driven sampling are disabled.
const POLLING_CONFIG: [(u8, u8, u8); 9] = [
    (PWR_MGMT_2, 0x00, 0xff),
    (INT_ENABLE, 0x00, 0x19),
    (FIFO_EN, 0x00, 0xff),
    (USER_CTRL, 0x00, 0x70),
    (SMPLRT_DIV, 19, 0xff),     // 1000 / (19 + 1) = 50 Hz
    (CONFIG, 0x04, 0x3f),       // 21 Hz accel / 20 Hz gyro bandwidth
    (GYRO_CONFIG, 0x18, 0xf8),  // ±2000 °/s, 16.4 LSB/(°/s)
    (ACCEL_CONFIG, 0x00, 0xf8), // ±2 g, 16384 LSB/g
    (PWR_MGMT_1, 0x01, 0xef),   // PLL with X-axis gyro, no sleep/cycle
];

/// One coherent set of motion measurements in sensor XYZ axis order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionSample {
    pub accel_mg: [i32; 3],
    pub gyro_mdps: [i32; 3],
    /// Chip temperature in hundredths of a degree Celsius.
    pub temp_centi_c: i32,
}

impl MotionSample {
    fn from_registers(data: [u8; 14]) -> Self {
        let signed = |i| i32::from(i16::from_be_bytes([data[i], data[i + 1]]));
        let accel = |i| round_div(signed(i) * 1_000, 16_384);
        // 16.4 LSB per degree/second, expressed as integer milli-degrees/s.
        let gyro = |i| round_div(signed(i) * 10_000, 164);
        Self {
            accel_mg: [accel(0), accel(2), accel(4)],
            gyro_mdps: [gyro(8), gyro(10), gyro(12)],
            temp_centi_c: 3_653 + round_div(signed(6) * 100, 340),
        }
    }
}

/// Round signed values to nearest integer, with ties away from zero.
fn round_div(value: i32, divisor: i32) -> i32 {
    if value < 0 {
        (value - divisor / 2) / divisor
    } else {
        (value + divisor / 2) / divisor
    }
}

/// Driver for an already-routed I²C bus. The caller owns the device and bus
/// leases, and may release them as soon as each method returns.
pub struct Mpu6050 {
    address: u8,
    initialized: bool,
    high_rate: bool,
}

impl Mpu6050 {
    /// Allow the gyroscope/PLL and low-pass filter to settle after waking.
    /// The caller should wait outside any I²C lease before the first sample.
    pub const SETTLE_MS: u32 = 100;

    pub const fn new(address: u8) -> Self {
        Self {
            address,
            initialized: false,
            high_rate: false,
        }
    }

    /// Configure the raw sensor for closed-loop control: 1 kHz output and
    /// 94 Hz gyro / 98 Hz accel bandwidth. Both full-scale ranges remain
    /// identical to the default polling configuration.
    pub const fn new_high_rate(address: u8) -> Self {
        Self {
            address,
            initialized: false,
            high_rate: true,
        }
    }

    fn configured_value(&self, reg: u8, default: u8) -> u8 {
        if self.high_rate {
            match reg {
                SMPLRT_DIV => 0,
                CONFIG => 0x02,
                INT_ENABLE => DATA_READY,
                _ => default,
            }
        } else {
            default
        }
    }

    fn check_address(&self) -> Result<(), HalError> {
        if matches!(self.address, 0x68 | 0x69) {
            Ok(())
        } else {
            Err(HalError::InvalidChannel)
        }
    }

    fn read_register(&self, bus: &mut dyn I2cBus, reg: u8) -> Result<u8, HalError> {
        let mut data = [0];
        bus.write_read(self.address, &[reg], &mut data)?;
        Ok(data[0])
    }

    fn write_register(&self, bus: &mut dyn I2cBus, reg: u8, value: u8) -> Result<(), HalError> {
        bus.write(self.address, &[reg, value])
    }

    /// Read and verify WHO_AM_I without changing any device registers.
    /// The register contains 0x68 at either bus address (AD0 is excluded).
    pub fn probe(&mut self, bus: &mut dyn I2cBus) -> Result<u8, HalError> {
        self.check_address()?;
        let result = match self.read_register(bus, WHO_AM_I) {
            Ok(WHO_AM_I_VALUE) => Ok(WHO_AM_I_VALUE),
            Ok(_) => Err(HalError::Unsupported),
            Err(e) => Err(e),
        };
        if result.is_err() {
            self.initialized = false;
        }
        result
    }

    /// Verify identity, wake on the internal oscillator, configure all axes,
    /// select the gyro PLL, and verify the programmed settings. Does not
    /// issue a device reset or wait under the caller's bus lease.
    /// Wait at least `SETTLE_MS` before taking the first sample.
    pub fn initialize(&mut self, bus: &mut dyn I2cBus) -> Result<(), HalError> {
        self.initialized = false;
        self.probe(bus)?;
        // Select the internal oscillator before enabling the axes. This
        // also works when the previous configuration put X gyro in standby.
        self.write_register(bus, PWR_MGMT_1, 0x00)?;
        if self.high_rate {
            // Read INT_STATUS explicitly to clear the DATA_RDY latch.
            // Disable INT_RD_CLEAR left over from any previous firmware.
            self.write_register(bus, INT_PIN_CFG, 0)?;
            if self.read_register(bus, INT_PIN_CFG)? & 0xfe != 0 {
                return Err(HalError::ProtocolError);
            }
        }
        for (reg, value, _) in POLLING_CONFIG {
            self.write_register(bus, reg, self.configured_value(reg, value))?;
        }
        for (reg, value, mask) in POLLING_CONFIG {
            let expected = self.configured_value(reg, value);
            if self.read_register(bus, reg)? & mask != expected {
                return Err(HalError::ProtocolError);
            }
        }
        self.initialized = true;
        Ok(())
    }

    /// Read the latest sample with one repeated-start 14-byte transaction.
    /// The MPU6050 latches its user-facing sensor registers across this
    /// burst, so acceleration, temperature and angular velocity agree in
    /// time. Reinitialize after an I²C error before sampling again.
    pub fn sample(&mut self, bus: &mut dyn I2cBus) -> Result<MotionSample, HalError> {
        self.check_address()?;
        if !self.initialized {
            return Err(HalError::NotAttached);
        }
        let mut data = [0; 14];
        if let Err(error) = bus.write_read(self.address, &[ACCEL_XOUT_H], &mut data) {
            self.initialized = false;
            return Err(error);
        }
        Ok(MotionSample::from_registers(data))
    }

    /// Read INT_STATUS and the 14-byte coherent sample in one burst.
    /// None means the sensor has not produced another sample since its
    /// previous DATA_RDY status read. A bus failure requires reinitialization.
    /// This method requires the high-rate configuration, and callers should
    /// not interleave ordinary sample() reads with fresh-sample reads.
    pub fn sample_fresh(&mut self, bus: &mut dyn I2cBus) -> Result<Option<MotionSample>, HalError> {
        self.check_address()?;
        if !self.initialized {
            return Err(HalError::NotAttached);
        }
        if !self.high_rate {
            return Err(HalError::Unsupported);
        }
        let mut data = [0; 15];
        if let Err(error) = bus.write_read(self.address, &[INT_STATUS], &mut data) {
            self.initialized = false;
            return Err(error);
        }
        if data[0] & DATA_READY == 0 {
            return Ok(None);
        }
        let mut registers = [0; 14];
        registers.copy_from_slice(&data[1..]);
        Ok(Some(MotionSample::from_registers(registers)))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use self::std::vec::Vec;
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Operation {
        Write(u8, u8),
        Read(u8, usize),
    }

    struct MockBus {
        address: u8,
        registers: [u8; 0x80],
        operations: Vec<Operation>,
        fail_at: Option<(usize, HalError)>,
        ignore_write: Option<u8>,
    }

    impl MockBus {
        fn new(address: u8) -> Self {
            let mut registers = [0; 0x80];
            registers[usize::from(WHO_AM_I)] = WHO_AM_I_VALUE;
            registers[usize::from(PWR_MGMT_1)] = 0x40; // reset default: asleep
            Self {
                address,
                registers,
                operations: Vec::new(),
                fail_at: None,
                ignore_write: None,
            }
        }

        fn record(&mut self, addr7: u8, op: Operation) -> Result<(), HalError> {
            assert_eq!(addr7, self.address);
            let index = self.operations.len();
            self.operations.push(op);
            if let Some((failed, error)) = self.fail_at {
                if index == failed {
                    return Err(error);
                }
            }
            Ok(())
        }

        fn set_sample(&mut self, data: [i16; 7]) {
            for (i, value) in data.into_iter().enumerate() {
                let start = usize::from(ACCEL_XOUT_H) + 2 * i;
                self.registers[start..start + 2].copy_from_slice(&value.to_be_bytes());
            }
        }
    }

    impl I2cBus for MockBus {
        fn write(&mut self, addr7: u8, bytes: &[u8]) -> Result<(), HalError> {
            assert_eq!(bytes.len(), 2);
            let (reg, value) = (bytes[0], bytes[1]);
            self.record(addr7, Operation::Write(reg, value))?;
            if self.ignore_write != Some(reg) {
                self.registers[usize::from(reg)] = value;
            }
            Ok(())
        }

        fn read(&mut self, _: u8, _: &mut [u8]) -> Result<(), HalError> {
            panic!("MPU6050 reads must include a register address")
        }

        fn write_read(&mut self, addr7: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError> {
            assert_eq!(wr.len(), 1);
            self.record(addr7, Operation::Read(wr[0], rd.len()))?;
            let start = usize::from(wr[0]);
            rd.copy_from_slice(&self.registers[start..start + rd.len()]);
            if wr[0] == INT_STATUS {
                self.registers[usize::from(INT_STATUS)] = 0;
            }
            Ok(())
        }
    }

    #[test]
    fn high_rate_configuration_and_fresh_sample_preserve_default_polling() {
        let mut bus = MockBus::new(0x68);
        let mut sensor = Mpu6050::new_high_rate(0x68);
        bus.registers[usize::from(INT_PIN_CFG)] = 0x10;
        sensor.initialize(&mut bus).unwrap();
        for (reg, expected) in [
            (SMPLRT_DIV, 0),
            (CONFIG, 2),
            (INT_ENABLE, 1),
            (INT_PIN_CFG, 0),
        ] {
            assert_eq!(bus.registers[usize::from(reg)], expected);
        }

        bus.set_sample([0, 16384, 0, 0, 164, 0, 0]);
        assert_eq!(sensor.sample_fresh(&mut bus), Ok(None));
        bus.registers[usize::from(INT_STATUS)] = DATA_READY;
        let sample = sensor.sample_fresh(&mut bus).unwrap().unwrap();
        assert_eq!(sample.accel_mg, [0, 1000, 0]);
        assert_eq!(sample.gyro_mdps, [10_000, 0, 0]);
        assert_eq!(sensor.sample_fresh(&mut bus), Ok(None));
        assert_eq!(
            bus.operations.last(),
            Some(&Operation::Read(INT_STATUS, 15))
        );
        bus.fail_at = Some((bus.operations.len(), HalError::Timeout));
        assert_eq!(sensor.sample_fresh(&mut bus), Err(HalError::Timeout));
        assert_eq!(sensor.sample_fresh(&mut bus), Err(HalError::NotAttached));

        let mut polling = Mpu6050::new(0x68);
        bus.fail_at = None;
        polling.initialize(&mut bus).unwrap();
        assert_eq!(bus.registers[usize::from(SMPLRT_DIV)], 19);
        assert_eq!(bus.registers[usize::from(CONFIG)], 4);
        assert_eq!(bus.registers[usize::from(INT_ENABLE)], 0);
        assert_eq!(polling.sample_fresh(&mut bus), Err(HalError::Unsupported));
    }

    #[test]
    fn probe_is_read_only_for_both_addresses_and_rejects_other_chips() {
        for address in [0x68, 0x69] {
            let mut bus = MockBus::new(address);
            let mut sensor = Mpu6050::new(address);
            assert_eq!(sensor.probe(&mut bus), Ok(0x68));
            assert_eq!(bus.operations, [Operation::Read(WHO_AM_I, 1)]);
            bus.registers[usize::from(WHO_AM_I)] = 0x70;
            bus.operations.clear();
            assert_eq!(sensor.initialize(&mut bus), Err(HalError::Unsupported));
            assert_eq!(bus.operations, [Operation::Read(WHO_AM_I, 1)]);
        }
    }

    #[test]
    fn reject_invalid_addresses_before_touching_the_bus() {
        for address in [0x00, 0x50, 0x67, 0x6a, 0xd0, 0xff] {
            let mut bus = MockBus::new(0x68);
            let mut sensor = Mpu6050::new(address);
            assert_eq!(sensor.probe(&mut bus), Err(HalError::InvalidChannel));
            assert_eq!(sensor.initialize(&mut bus), Err(HalError::InvalidChannel));
            assert_eq!(sensor.sample(&mut bus), Err(HalError::InvalidChannel));
            assert!(bus.operations.is_empty());
        }
    }

    #[test]
    fn configuration_wakes_and_verifies_all_polling_settings() {
        let mut bus = MockBus::new(0x68);
        let mut sensor = Mpu6050::new(0x68);
        bus.registers[usize::from(PWR_MGMT_2)] = 0xff;
        bus.registers[usize::from(USER_CTRL)] = 0x60;
        bus.registers[usize::from(FIFO_EN)] = 0xff;
        assert_eq!(sensor.sample(&mut bus), Err(HalError::NotAttached));
        assert!(bus.operations.is_empty());
        sensor.initialize(&mut bus).unwrap();
        assert_eq!(bus.operations[0], Operation::Read(WHO_AM_I, 1));
        assert_eq!(bus.operations[1], Operation::Write(PWR_MGMT_1, 0));
        assert_eq!(bus.operations.len(), 2 + POLLING_CONFIG.len() * 2);
        for (reg, value, _) in POLLING_CONFIG {
            assert_eq!(bus.registers[usize::from(reg)], value);
            assert!(bus.operations.contains(&Operation::Write(reg, value)));
            assert!(bus.operations.contains(&Operation::Read(reg, 1)));
        }
        assert_eq!(bus.registers[0x6b], 1);
        assert_eq!(bus.registers[0x19], 19);
        assert_eq!(bus.registers[0x1a], 4);
        assert_eq!(bus.registers[0x1b], 0x18);
        assert_eq!(bus.registers[0x1c], 0);
    }

    #[test]
    fn one_burst_decodes_signed_axes_and_temperature_in_physical_units() {
        let mut bus = MockBus::new(0x69);
        let mut sensor = Mpu6050::new(0x69);
        sensor.initialize(&mut bus).unwrap();
        bus.operations.clear();
        bus.set_sample([16384, -8192, -32768, 340, 164, -82, 0]);
        assert_eq!(
            sensor.sample(&mut bus),
            Ok(MotionSample {
                accel_mg: [1000, -500, -2000],
                gyro_mdps: [10000, -5000, 0],
                temp_centi_c: 3753,
            })
        );
        assert_eq!(bus.operations, [Operation::Read(ACCEL_XOUT_H, 14)]);

        bus.operations.clear();
        bus.set_sample([32767, 8192, -1, -340, -32768, 32767, 1]);
        assert_eq!(
            sensor.sample(&mut bus),
            Ok(MotionSample {
                accel_mg: [2000, 500, 0],
                gyro_mdps: [-1998049, 1997988, 61],
                temp_centi_c: 3553,
            })
        );
        assert_eq!(bus.operations, [Operation::Read(ACCEL_XOUT_H, 14)]);
    }

    #[test]
    fn ignored_configuration_write_is_detected_and_sampling_stays_disabled() {
        let mut sensor = Mpu6050::new(0x68);
        let mut bus = MockBus::new(0x68);
        bus.ignore_write = Some(GYRO_CONFIG);
        assert_eq!(sensor.initialize(&mut bus), Err(HalError::ProtocolError));
        let count = bus.operations.len();
        assert_eq!(sensor.sample(&mut bus), Err(HalError::NotAttached));
        assert_eq!(bus.operations.len(), count);
        bus.ignore_write = None;
        sensor.initialize(&mut bus).unwrap();
        assert!(sensor.sample(&mut bus).is_ok());
    }

    #[test]
    fn every_initialization_bus_failure_preserves_the_error_and_disables_sampling() {
        for index in 0..(2 + POLLING_CONFIG.len() * 2) {
            let mut sensor = Mpu6050::new(0x68);
            let mut bus = MockBus::new(0x68);
            bus.fail_at = Some((index, HalError::Timeout));
            assert_eq!(sensor.initialize(&mut bus), Err(HalError::Timeout));
            assert_eq!(bus.operations.len(), index + 1);
            assert_eq!(sensor.sample(&mut bus), Err(HalError::NotAttached));
        }
    }

    #[test]
    fn sample_or_probe_failure_requires_reinitialization() {
        let mut sensor = Mpu6050::new(0x69);
        let mut bus = MockBus::new(0x69);
        sensor.initialize(&mut bus).unwrap();
        bus.fail_at = Some((bus.operations.len(), HalError::BusNack));
        assert_eq!(sensor.sample(&mut bus), Err(HalError::BusNack));
        assert_eq!(sensor.sample(&mut bus), Err(HalError::NotAttached));
        bus.fail_at = None;
        assert_eq!(sensor.probe(&mut bus), Ok(0x68));
        assert_eq!(sensor.sample(&mut bus), Err(HalError::NotAttached));
        sensor.initialize(&mut bus).unwrap();
        assert!(sensor.sample(&mut bus).is_ok());

        bus.fail_at = Some((bus.operations.len(), HalError::Timeout));
        assert_eq!(sensor.probe(&mut bus), Err(HalError::Timeout));
        assert_eq!(sensor.sample(&mut bus), Err(HalError::NotAttached));
    }
}
