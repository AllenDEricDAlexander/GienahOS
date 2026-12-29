//! Startup-only MPU6050 self-test and DMP bias transport, following the
//! supplied 0327 InvenSense Motion Driver (MPU6050, 64-bit arithmetic branch).
use super::*;

const I2C_MST_CTRL: u8 = 0x24;
const ACCEL_OFFS: u8 = 0x06;
const PROD_ID: u8 = 0x0c;
const SELF_TEST_X: u8 = 0x0d;
const ACCEL_XOUT_H: u8 = 0x3b;
const RAW_PACKET_BYTES: usize = 12;
const GYRO_TEST_SENS: i64 = 32768 / 250;
const ACCEL_TEST_SENS: i64 = 32768 / 16;
const Q16: i32 = 65_536;
const GYRO_SF: i64 = 46_850_825; // vendor DMP_SAMPLE_RATE = 200
const ACCEL_SENS: i64 = 16_384; // normal ±2 g, full sensitivity
const GYRO_BIAS_MAX_DPS: i32 = 4;
const HANDHELD_GYRO_BIAS_MAX_DPS: i32 = 4;
const EXTRA_STILL_GYRO_DPS: i32 = 2;
const REGULAR_SETTLE_MS: u32 = 20;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum BiasMode {
    Workbench,
    HandheldGyroOnly,
    HandheldUpright,
}

impl BiasMode {
    fn handheld(self) -> bool {
        !matches!(self, Self::Workbench)
    }
}

#[derive(Clone, Copy)]
struct Biases {
    gyro: [i32; 3],  // dps in Q16
    accel: [i32; 3], // g in Q16, including the measured gravity vector
    level: bool,     // the entire regular capture is a valid Z-axis gravity reference
}

fn gravity_norm_squared(accel: [i32; 3]) -> i64 {
    accel.into_iter().map(|n| i64::from(n).pow(2)).sum()
}

fn plausible_gravity(norm_squared: i64, counts_per_g: i64, handheld: bool) -> bool {
    // Workbench mode accepts stationary MPU6050 Z-axis zero-g tolerances down
    // to 0.886 g (1815 / 2048 counts at ±16 g). Handheld modes widen
    // the envelope to ~0.78..1.20 g (1600..2460 counts) so ±0.10 g vertical
    // hand tremor around physical Z≈1859 does not abort startup calibration,
    // while still rejecting unsettled ±2 g scale outliers, drops, or throws.
    let (min_counts, max_z_counts, max_xy_counts) = if handheld {
        (1600, 2460, 0)
    } else {
        (1815, 2191, 102)
    };
    let min = min_counts * counts_per_g / ACCEL_TEST_SENS;
    let max_z = max_z_counts * counts_per_g / ACCEL_TEST_SENS;
    let max_xy = max_xy_counts * counts_per_g / ACCEL_TEST_SENS;
    (min * min..=max_z * max_z + 2 * max_xy * max_xy).contains(&norm_squared)
}

fn full_accel_sensitivity(
    bus: &mut dyn I2cBus,
    diagnostics: &mut BiasDiagnostics,
) -> Result<bool, HalError> {
    // Same product revision detection as mpu_init(). The half-sensitivity
    // variants and unknown revisions must not receive a full-scale bias.
    let mut rev = [0; 6];
    bus.write_read(MPU_ADDR, &[ACCEL_OFFS], &mut rev)?;
    let code = (rev[5] & 1) << 2 | (rev[3] & 1) << 1 | (rev[1] & 1);
    diagnostics.revision = code;
    Ok(match code {
        2 => true,
        0 => {
            let product = read_reg(bus, PROD_ID)? & 0x0f;
            diagnostics.product_id = Some(product);
            if product == 4 {
                diagnostics.reason = BiasReason::HalfSensitivity;
            }
            !matches!(product, 0 | 4)
        }
        1 => {
            diagnostics.reason = BiasReason::HalfSensitivity;
            false
        }
        _ => false,
    })
}

fn get_st_biases(
    bus: &mut dyn I2cBus,
    delay_ms: &mut impl FnMut(u32),
    hw_test: bool,
    mode: BiasMode,
    diagnostics: &mut BiasDiagnostics,
) -> Result<Option<Biases>, HalError> {
    diagnostics.stage = if hw_test {
        BiasStage::Stimulated
    } else {
        BiasStage::Regular
    };
    diagnostics.reason = BiasReason::CaptureConfig;
    // Original get_st_biases() sequence, with no DMP/I2C master running.
    bus.write(MPU_ADDR, &[PWR_MGMT_1, 1, 0])?;
    delay_ms(200);
    for reg in [INT_ENABLE, FIFO_EN, PWR_MGMT_1, I2C_MST_CTRL, USER_CTRL] {
        write_reg(bus, reg, 0)?;
    }
    write_reg(bus, USER_CTRL, DMP_FIFO_RESET)?;
    delay_ms(15);
    write_reg(bus, CONFIG, 1)?; // 188 Hz
    write_reg(bus, SMPLRT_DIV, 0)?; // 1 kHz
    let stimulus = if hw_test { 0xe0 } else { 0 };
    write_reg(bus, GYRO_CONFIG, stimulus)?; // ±250 dps
    write_reg(bus, ACCEL_CONFIG, 0x18 | stimulus)?; // ±16 g
    if hw_test {
        delay_ms(200);
    }
    // An acknowledged but ignored range/stimulus write would invalidate the
    // scale and could mistake physical motion for a self-test response.
    for (reg, value, mask) in [
        (CONFIG, 1, 0x3f),
        (SMPLRT_DIV, 0, 0xff),
        (GYRO_CONFIG, stimulus, 0xf8),
        (ACCEL_CONFIG, 0x18 | stimulus, 0xf8),
    ] {
        if read_reg(bus, reg)? & mask != value {
            return Ok(None);
        }
    }
    // Normal operation used ±2 g, ±2000 dps and a different LPF. The first
    // samples after changing range/filter/rate may still be transitioning.
    // Keep FIFO disabled for a bounded settling interval, then collect the
    // complete regular 50 ms capture under the unchanged motion checks.
    // Stimulated capture already waits 200 ms after the mode change.
    if !hw_test {
        delay_ms(REGULAR_SETTLE_MS);
    }
    write_reg(bus, USER_CTRL, 0x40)?;
    write_reg(bus, FIFO_EN, 0x78)?; // accel + XYZ gyro, 12 bytes per packet
    if read_reg(bus, USER_CTRL)? & 0xf0 != 0x40 || read_reg(bus, FIFO_EN)? != 0x78 {
        return Ok(None);
    }
    delay_ms(50);
    write_reg(bus, FIFO_EN, 0)?;
    if read_reg(bus, FIFO_EN)? != 0 {
        return Ok(None);
    }

    if read_reg(bus, INT_STATUS)? & FIFO_OVERFLOW != 0 {
        diagnostics.reason = BiasReason::FifoOverflow;
        return Ok(None);
    }
    let mut count = [0; 2];
    bus.write_read(MPU_ADDR, &[FIFO_COUNT_H], &mut count)?;
    let count = u16::from_be_bytes(count);
    let packets = usize::from(count) / RAW_PACKET_BYTES;
    let statistics = if hw_test {
        &mut diagnostics.stimulated
    } else {
        &mut diagnostics.regular
    };
    let stats = statistics.insert(BiasCaptureStats {
        fifo_bytes: count,
        complete_packets: packets as u16,
        trailing_bytes: (usize::from(count) % RAW_PACKET_BYTES) as u8,
        ..BiasCaptureStats::default()
    });
    // Stopping FIFO_EN may interrupt the last record partway through. The
    // vendor averages complete records only; the next capture or DMP enable
    // resets FIFO and discards the leftover bytes.
    if !(32..=64).contains(&packets) {
        diagnostics.reason = BiasReason::FifoCount;
        return Ok(None);
    }

    let mut sum = [0i32; 6];
    let mut min = [i32::MAX; 6];
    let mut max = [i32::MIN; 6];
    let mut data = [0; RAW_PACKET_BYTES];
    let mut saturated = false;
    if !hw_test {
        stats.gravity_min_sq = u32::MAX;
    }
    for index in 0..packets {
        bus.write_read(MPU_ADDR, &[FIFO_R_W], &mut data)?;
        let axes: [i32; 6] =
            core::array::from_fn(|i| i32::from(i16::from_be_bytes([data[2 * i], data[2 * i + 1]])));
        if !hw_test {
            let norm = gravity_norm_squared([axes[0], axes[1], axes[2]]);
            // The sum of squares of three signed 16-bit readings fits u32.
            stats.gravity_min_sq = stats.gravity_min_sq.min(norm as u32);
            stats.gravity_max_sq = stats.gravity_max_sq.max(norm as u32);
            if !plausible_gravity(norm, ACCEL_TEST_SENS, mode.handheld()) {
                stats.gravity_bad_count += 1;
                stats.gravity_first_bad.get_or_insert(index as u8);
                stats.gravity_last_bad = Some(index as u8);
            }
        }
        for (i, value) in axes.into_iter().enumerate() {
            if value <= i32::from(i16::MIN) + 1 || value >= i32::from(i16::MAX) - 1 {
                saturated = true;
            }
            sum[i] += value;
            min[i] = min[i].min(value);
            max[i] = max[i].max(value);
        }
    }
    stats.samples_read = packets as u8;
    stats.min = min.map(|n| n as i16);
    stats.max = max.map(|n| n as i16);
    stats.mean = sum.map(|n| (n / packets as i32) as i16);
    if saturated {
        diagnostics.reason = BiasReason::Saturated;
        return Ok(None);
    }
    if stats.gravity_bad_count != 0 {
        diagnostics.reason = BiasReason::Gravity;
        return Ok(None);
    }
    // Even with the internal stimulus enabled, a motionless sensor has a
    // stable output. Bound peak-to-peak motion in both sets, not just the mean.
    // Handheld mode tolerates gentle upright hand micro-tremor (~0.088 g,
    // ~2.1 dps p2p) while rejecting power-switch flip jolts so transient
    // hand rocking is never baked into D_EXT_GYRO_BIAS.
    let (max_accel_span, max_gyro_span, max_gyro_dps) = if mode.handheld() {
        (180, 280, HANDHELD_GYRO_BIAS_MAX_DPS)
    } else {
        (82, 196, GYRO_BIAS_MAX_DPS)
    };
    for i in 0..6 {
        if max[i] - min[i] > if i < 3 { max_accel_span } else { max_gyro_span } {
            diagnostics.reason = BiasReason::Motion;
            return Ok(None);
        }
    }
    let magnitude = |i: usize| min[i].abs().max(max[i].abs());
    if !hw_test
        && (3..6).any(|i| i64::from(magnitude(i)) > i64::from(max_gyro_dps) * GYRO_TEST_SENS)
    {
        diagnostics.reason = BiasReason::GyroRange;
        return Ok(None);
    }
    // Z-axis gravity is required for accelerometer bias only. HandheldUpright
    // matches official 0327 run_self_test() by writing dmp_set_accel_bias()
    // when the car is held near vertical (~±12° Pitch, ~±14° Roll), while
    // falling back to GyroOnly when resting on its -31.46° tail stand.
    let level = !hw_test
        && match mode {
            BiasMode::Workbench => {
                magnitude(0) <= 102
                    && magnitude(1) <= 102
                    && min[2].abs().min(max[2].abs()) >= 1815
                    && magnitude(2) <= 2191
                    && min[2].signum() == max[2].signum()
            }
            BiasMode::HandheldGyroOnly => false,
            BiasMode::HandheldUpright => {
                magnitude(0) <= 430
                    && magnitude(1) <= 500
                    && min[2].abs().min(max[2].abs()) >= 1600
                    && magnitude(2) <= 2460
                    && min[2].signum() == max[2].signum()
            }
        };

    let q16 =
        |i: usize, sens: i64| (i64::from(sum[i]) * i64::from(Q16) / sens / packets as i64) as i32;
    let gyro = core::array::from_fn(|i| q16(i + 3, GYRO_TEST_SENS));
    let accel = core::array::from_fn(|i| q16(i, ACCEL_TEST_SENS));
    Ok(Some(Biases { gyro, accel, level }))
}

fn shift_passes(measured: f32, code: u8, base: f32, factor: f32, low: f32, high: f32) -> bool {
    if code == 0 {
        return measured >= low && measured <= high;
    }
    let mut factory = base;
    for _ in 1..code {
        factory *= factor;
    }
    f32::from_bits((measured / factory - 1.0).to_bits() & 0x7fff_ffff) <= 0.14
}

fn accel_self_test(regular: Biases, stimulated: Biases, trim: [u8; 4]) -> u8 {
    let mut failed = 0;
    for i in 0..3 {
        let code = ((trim[i] & 0xe0) >> 3) | ((trim[3] >> (4 - 2 * i)) & 3);
        let measured = (regular.accel[i] - stimulated.accel[i]).abs() as f32 / Q16 as f32;
        if !shift_passes(measured, code, 0.34, 1.034, 0.3, 0.95) {
            failed |= 1 << i;
        }
    }
    failed
}

fn gyro_self_test(regular: Biases, stimulated: Biases, trim: [u8; 4]) -> u8 {
    let mut failed = 0;
    for i in 0..3 {
        let code = trim[i] & 0x1f;
        let measured = (regular.gyro[i] - stimulated.gyro[i]).abs() as f32 / Q16 as f32;
        if !shift_passes(
            measured,
            code,
            3275.0 / GYRO_TEST_SENS as f32,
            1.046,
            10.0,
            105.0,
        ) {
            failed |= 1 << i;
        }
    }
    failed
}

fn collect_self_test(
    bus: &mut dyn I2cBus,
    delay_ms: &mut impl FnMut(u32),
    mode: BiasMode,
    diagnostics: &mut BiasDiagnostics,
) -> Result<Option<Biases>, HalError> {
    let Some(regular) = get_st_biases(bus, delay_ms, false, mode, diagnostics)? else {
        return Ok(None);
    };
    let Some(stimulated) = get_st_biases(bus, delay_ms, true, mode, diagnostics)? else {
        return Ok(None);
    };
    // Internal stimulus can legitimately change the sign of an accel axis.
    // Comparing the raw gravity-bearing vectors tests the stimulus response
    // without introducing an artificial ±1 g jump when Z crosses zero.
    diagnostics.stage = BiasStage::Factory;
    diagnostics.reason = BiasReason::SelfTestFailed;
    let mut trim = [0; 4];
    bus.write_read(MPU_ADDR, &[SELF_TEST_X], &mut trim)?;
    diagnostics.accel_failed = accel_self_test(regular, stimulated, trim);
    diagnostics.gyro_failed = gyro_self_test(regular, stimulated, trim);
    Ok((diagnostics.accel_failed == 0 && diagnostics.gyro_failed == 0).then_some(regular))
}

fn still_after_restore(
    bus: &mut dyn I2cBus,
    baseline: Biases,
    mode: BiasMode,
    diagnostics: &mut BiasDiagnostics,
) -> Result<BiasCalibration, HalError> {
    diagnostics.stage = BiasStage::Restore;
    let mut data = [0; 14]; // normal ±2 g, ±2000 dps; skip temperature at bytes 6..8
    bus.write_read(MPU_ADDR, &[ACCEL_XOUT_H], &mut data)?;
    let raw: [i16; 6] = core::array::from_fn(|i| {
        let j = if i < 3 { 2 * i } else { 2 * i + 2 };
        i16::from_be_bytes([data[j], data[j + 1]])
    });
    diagnostics.restored = Some(raw);
    let accel: [i32; 3] = core::array::from_fn(|i| i32::from(raw[i]) * 4);
    let mut level = baseline.level;
    let mut gravity_change_squared = 0_i64;
    let mut extra_still = false;
    let (max_gyro_dps, max_accel_delta, max_gyro_delta) = if mode.handheld() {
        (HANDHELD_GYRO_BIAS_MAX_DPS, 5_500, 2 * Q16)
    } else {
        (GYRO_BIAS_MAX_DPS, 2_621, Q16)
    };
    for (i, value) in accel.into_iter().enumerate() {
        let gyro = (i64::from(raw[i + 3]) * i64::from(10 * Q16) / 164) as i32;
        if gyro.abs() > max_gyro_dps * Q16 {
            diagnostics.reason = BiasReason::RestoreGyroRange;
            return Ok(BiasCalibration::None);
        }
        let accel_change = value - baseline.accel[i];
        if accel_change.abs() > max_accel_delta || (gyro - baseline.gyro[i]).abs() > max_gyro_delta
        {
            diagnostics.reason = BiasReason::RestoreMotion;
            return Ok(BiasCalibration::None);
        }
        gravity_change_squared += i64::from(accel_change).pow(2);
        extra_still |= gyro.abs().max(baseline.gyro[i].abs()) > EXTRA_STILL_GYRO_DPS * Q16;
        level &= match mode {
            BiasMode::Workbench => {
                if i == 2 {
                    value.signum() == baseline.accel[2].signum()
                        && (-7456..=4587).contains(&(value.abs() - Q16))
                } else {
                    value.abs() <= 3276
                }
            }
            BiasMode::HandheldGyroOnly => false,
            BiasMode::HandheldUpright => match i {
                0 => value.abs() <= 14_000,
                1 => value.abs() <= 16_500,
                _ => {
                    value.signum() == baseline.accel[2].signum()
                        && (-14_500..=13_500).contains(&(value.abs() - Q16))
                }
            },
        };
    }
    // A larger constant gyro value can also represent slow physical
    // rotation. Require tighter gravity-vector agreement across both
    // captures for that case in workbench mode.
    if !mode.handheld() && extra_still && gravity_change_squared > i64::from(Q16 / 40).pow(2) {
        diagnostics.reason = BiasReason::RestoreMotion;
        return Ok(BiasCalibration::None);
    }
    if level {
        Ok(BiasCalibration::Both)
    } else if plausible_gravity(gravity_norm_squared(accel), i64::from(Q16), mode.handheld()) {
        Ok(BiasCalibration::GyroOnly)
    } else {
        diagnostics.reason = BiasReason::RestoreGravity;
        Ok(BiasCalibration::None)
    }
}

fn write_biases(bus: &mut dyn I2cBus, biases: Biases, write_accel: bool) -> Result<(), HalError> {
    for (i, raw) in biases.gyro.into_iter().enumerate() {
        // The 0327 run_self_test() first multiplies each Q16 bias by
        // the restored sensor's sensitivity, then invokes dmp_set_*_bias().
        // Its fixed orientation is diag(-1,-1,+1).
        let sign = if i < 2 { -1 } else { 1 };
        let gyro = (raw as f32 * 16.4_f32) as i32;
        let gyro = ((i64::from(gyro) * sign * GYRO_SF) >> 30) as i32;
        write_memory(bus, 61 * 16 + i * 4, &gyro.to_be_bytes())?;
    }
    if !write_accel {
        return Ok(());
    }
    let mut accel_regs = [0; 12];
    for i in 0..3 {
        let sign = if i < 2 { -1 } else { 1 };
        let gravity = if i == 2 {
            biases.accel[2].signum() * Q16
        } else {
            0
        };
        let accel = i64::from(biases.accel[i] - gravity) * ACCEL_SENS * sign;
        let accel = ((accel * (ACCEL_SENS << 15)) >> 30) as i32;
        accel_regs[i * 4..i * 4 + 4].copy_from_slice(&accel.to_be_bytes());
    }
    write_memory(bus, 660, &accel_regs)
}

pub(super) fn run_self_test(
    bus: &mut dyn I2cBus,
    delay_ms: &mut impl FnMut(u32),
    mode: BiasMode,
) -> Result<BiasDiagnostics, HalError> {
    let mut diagnostics = BiasDiagnostics::new();
    if !full_accel_sensitivity(bus, &mut diagnostics)? {
        return Ok(diagnostics);
    }
    let captured = collect_self_test(bus, delay_ms, mode, &mut diagnostics);
    // Attempt restoration after every capture exit, including an I2C error.
    // Keep the first transport error; never enable DMP on a failed bus/restore.
    let restored = configure_sensor(bus, delay_ms);
    let captured = captured?;
    restored?;
    let Some(biases) = captured else {
        return Ok(diagnostics);
    };
    let status = still_after_restore(bus, biases, mode, &mut diagnostics)?;
    if status != BiasCalibration::None {
        write_biases(bus, biases, status == BiasCalibration::Both)?;
        diagnostics.bias = status;
        diagnostics.stage = BiasStage::Applied;
        diagnostics.reason = if status == BiasCalibration::Both {
            BiasReason::Both
        } else {
            BiasReason::GyroOnly
        };
    }
    Ok(diagnostics)
}
