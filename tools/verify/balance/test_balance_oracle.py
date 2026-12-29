"""End-to-end regression tests against the local vendor C source, no board needed."""

import dataclasses
import json
import math
import shutil
import struct
import subprocess
import sys
import unittest
from unittest.mock import patch
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)
from balance_oracle import (
    BalanceOracle, OracleSample, POSE_SOURCE_HASHES, find_vendor_root, reference_poses,
)


def sample(roll=0.0, pitch=0.0, gyro=0, tim3=0, tim4=0, **kwargs):
    return OracleSample(roll, pitch, gyro, tim3, tim4, **kwargs)


class VendorOracleTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not shutil.which("clang"):
            raise unittest.SkipTest("Host clang unavailable")
        try:
            cls.vendor_root = find_vendor_root()
        except FileNotFoundError as exc:
            raise unittest.SkipTest(str(exc)) from exc
        cls.oracle = BalanceOracle(cls.vendor_root)
        cls.with_ultrasound = BalanceOracle(cls.vendor_root, ultrasonic="factory")

    def test_provenance_and_default_gains(self):
        self.assertEqual(self.oracle.metadata["pwm_period_counts"], 1000)
        self.assertEqual(self.oracle.metadata["control_tick_ms"], 5)
        self.assertEqual(self.oracle.metadata["velocity_ticks"], 8)
        self.assertEqual(len(self.oracle.metadata["sources_sha256"]), 4)
        if (self.vendor_root / "Output" / "BST Balance 0327.axf").is_file():
            self.assertIn("gain constants match source", self.oracle.metadata["axf_check"])
            if (self.vendor_root / "Output" / "BST Balance 0327.hex").is_file():
                self.assertIn("flash bytes match AXF", self.oracle.metadata["hex_check"])
        output = self.oracle.run([sample()])[0]
        self.assertAlmostEqual(output.kp, 191.3, places=4)
        self.assertAlmostEqual(output.kd, 0.21, places=6)
        self.assertAlmostEqual(output.vp, 7.0, places=6)
        self.assertAlmostEqual(output.vi, 0.1, places=6)
        self.assertEqual((output.m1_signed_permille, output.m2_signed_permille), (0, 0))

    def test_raw_angle_and_gyro_signs_and_saturation(self):
        cases = [
            (sample(roll=1.0), (191, 191, 191, 191, 0x9000)),
            (sample(roll=-1.0), (191, 191, -191, -191, 0x6000)),
            (sample(gyro=164), (34, 34, 34, 34, 0x9000)),
            (sample(gyro=-164), (34, 34, -34, -34, 0x6000)),
            (sample(roll=-3.17), (606, 606, -606, -606, 0x6000)),
            (sample(roll=5.22), (998, 998, 998, 998, 0x9000)),
            (sample(roll=5.23), (1000, 1000, 1000, 1000, 0x9000)),
            (sample(roll=-34.16), (3000, 3000, -1000, -1000, 0x6000)),
            (sample(roll=34.16), (3000, 3000, 1000, 1000, 0x9000)),
        ]
        for output, (_, expected) in zip(self.oracle.run(s for s, _ in cases), cases):
            self.assertEqual(
                (
                    output.ccr3,
                    output.ccr4,
                    output.m1_signed_permille,
                    output.m2_signed_permille,
                    output.pb12_15,
                ),
                expected,
            )

    def test_protection_edges_and_original_stopflag_quirk(self):
        cases = [
            (sample(roll=50), (3000, 3000, 0)),
            (sample(roll=50.01), (0, 0, 1)),
            (sample(roll=-50), (3000, 3000, 0)),
            (sample(roll=-50.01), (0, 0, 1)),
            (sample(roll=1, pitch=10), (191, 191, 0)),
            (sample(roll=1, pitch=10.01), (0, 0, 0)),
            (sample(roll=1, pitch=-10), (191, 191, 0)),
            (sample(roll=1, pitch=-10.01), (0, 0, 0)),
        ]
        for output, (_, expected) in zip(self.oracle.run(s for s, _ in cases), cases):
            # The original second Roll if/else overrides the stop flag
            # after Pitch cutoff, but the CCRs remain zero.
            self.assertEqual((output.ccr3, output.ccr4, output.stopflag), expected)

    def test_direction_channels_are_electrical_m1_ch4_m2_ch3(self):
        output = self.oracle.run(
            [sample(bluetooth_direction=300), sample(bluetooth_direction=-300)]
        )
        self.assertEqual((output[0].ccr3, output[0].ccr4), (300, 300))
        self.assertEqual((output[0].m1_signed_permille, output[0].m2_signed_permille), (-300, 300))
        self.assertEqual(output[0].pb12_15, 0xA000)
        self.assertEqual((output[1].m1_signed_permille, output[1].m2_signed_permille), (300, -300))
        self.assertEqual(output[1].pb12_15, 0x5000)

    def test_velocity_uses_sum_and_old_output_at_eighth_tick(self):
        output = self.oracle.run([sample(tim3=10, tim4=-10)] * 17)
        for step in output[:7]:
            self.assertEqual((step.tim3_pulse, step.tim4_pulse), (10, 10))
            self.assertFalse(step.speed_updated)
            self.assertEqual((step.speed_out_used, step.speed_out_next), (0, 0))
        at_eighth = output[7]
        self.assertTrue(at_eighth.speed_updated)
        self.assertEqual(at_eighth.ccr3, 0)
        self.assertEqual(at_eighth.speed_out_used, 0)
        self.assertAlmostEqual(at_eighth.filtered_speed, 48.0, places=5)
        self.assertAlmostEqual(at_eighth.position, 48.0, places=5)
        self.assertAlmostEqual(at_eighth.speed_out_next, 340.8, places=4)
        self.assertEqual(output[8].ccr3, 340)
        self.assertAlmostEqual(output[15].filtered_speed, 81.6, places=4)
        self.assertAlmostEqual(output[15].position, 129.6, places=4)
        self.assertAlmostEqual(output[15].speed_out_next, 584.16, places=3)
        self.assertEqual(output[16].ccr3, 584)

    def test_encoder_sign_and_integral_target_only(self):
        opposite = self.oracle.run([sample(tim3=10, tim4=10)] * 8)
        self.assertEqual((opposite[-1].tim3_pulse, opposite[-1].tim4_pulse), (10, -10))
        self.assertEqual(opposite[-1].speed_out_next, 0)
        forward = self.oracle.run([sample(bluetooth_speed=800)] * 41)
        self.assertEqual(forward[7].filtered_speed, 0)
        self.assertAlmostEqual(forward[7].position, 800)
        self.assertAlmostEqual(forward[7].speed_out_next, 80)
        self.assertEqual(forward[8].ccr3, 80)
        self.assertAlmostEqual(forward[39].position, 3000)
        self.assertAlmostEqual(forward[39].speed_out_next, 300)
        self.assertEqual(forward[40].ccr3, 300)

    def test_fall_integral_reset_preserves_stock_ordering_and_quirk(self):
        start = [sample(bluetooth_speed=800)] * 7
        longitudinal = self.oracle.run(start + [sample(roll=50.01, bluetooth_speed=800)])[-1]
        self.assertTrue(longitudinal.speed_updated)
        self.assertEqual(longitudinal.stopflag, 1)
        self.assertEqual(longitudinal.position, 0)
        self.assertEqual(longitudinal.speed_out_next, 0)
        self.assertEqual(longitudinal.ccr3, 0)
        transverse = self.oracle.run(start + [sample(pitch=11, bluetooth_speed=800)])[-1]
        self.assertTrue(transverse.speed_updated)
        self.assertEqual(transverse.stopflag, 0)
        self.assertEqual(transverse.position, 800)
        self.assertEqual(transverse.ccr3, 0)
        self.assertAlmostEqual(transverse.speed_out_next, 80)

    def test_fresh_run_and_reset_pid_are_distinct(self):
        trace = self.oracle.run(
            [sample(tim3=10, tim4=-10)] * 8
            + [sample(reset_pid=True)]
            + [sample(reset=True)]
            + [sample()]
        )
        self.assertEqual(trace[8].tick, 9)
        self.assertAlmostEqual(trace[8].vp, 8)
        self.assertAlmostEqual(trace[8].vi, 0.4, places=6)
        self.assertAlmostEqual(trace[8].speed_out_used, 340.8, places=4)
        self.assertEqual(trace[9].tick, 1)
        self.assertAlmostEqual(trace[9].vp, 7)
        self.assertAlmostEqual(trace[9].vi, 0.1, places=6)
        self.assertEqual(trace[9].speed_out_used, 0)
        self.assertEqual(trace[9].position, 0)
        self.assertEqual(trace[10].tick, 2)
        self.assertEqual(self.oracle.run([sample()])[0], trace[9])

    def test_missing_ultrasound_vs_intentionally_disabled(self):
        no_ultrasound = self.oracle.run([sample()] * 9)
        factory_missing = self.with_ultrasound.run([sample()] * 9)
        self.assertEqual(no_ultrasound[7].position, 0)
        self.assertEqual(no_ultrasound[7].speed_out_next, 0)
        self.assertEqual(factory_missing[7].ultrasonic_bias, -300)
        self.assertEqual(factory_missing[7].position, -300)
        self.assertAlmostEqual(factory_missing[7].speed_out_next, -30)
        self.assertEqual(factory_missing[8].m1_signed_permille, -30)
        in_follow_range = self.with_ultrasound.run([sample(echo_ticks=6)] * 8)
        self.assertEqual(in_follow_range[7].ultrasonic_bias, 500)
        self.assertEqual(in_follow_range[7].position, 500)
        moving = self.with_ultrasound.run([sample(bluetooth_speed=800)] * 8)
        self.assertEqual(moving[7].ultrasonic_bias, 0)
        self.assertEqual(moving[7].position, 800)

    def test_refuses_undefined_vendor_float_to_short_input(self):
        with self.assertRaisesRegex(RuntimeError, "float-to-s16 overflow"):
            self.oracle.run([sample(roll=180)])
        with self.assertRaisesRegex(ValueError, "signed 16-bit"):
            self.oracle.run([sample(tim3=32768)])
        with self.assertRaisesRegex(ValueError, "pitch_deg"):
            self.oracle.run([sample(pitch=float("nan"))])

    def test_json_lines_cli_matches_python_callable(self):
        one = sample(roll=-2.0, gyro=30, tim3=-7, tim4=7)
        result = subprocess.run(
            [sys.executable, str(Path(__file__).with_name("balance_oracle.py")), "--vendor-root", str(self.vendor_root)],
            input=json.dumps(dataclasses.asdict(one)) + "\n",
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertEqual(json.loads(result.stdout), dataclasses.asdict(self.oracle.run([one])[0]))



def quaternion_packet(roll=0.0, pitch=0.0, yaw=0.0, gyro=0, *, negate=False):
    r, p, y = (math.radians(a) / 2 for a in (roll, pitch, yaw))
    cr, sr, cp, sp, cy, sy = math.cos(r), math.sin(r), math.cos(p), math.sin(p), math.cos(y), math.sin(y)
    q = (
        cr * cp * cy + sr * sp * sy,
        sr * cp * cy - cr * sp * sy,
        cr * sp * cy + sr * cp * sy,
        cr * cp * sy - sr * sp * cy,
    )
    return struct.pack(
        ">4i6h4B", *(round(v * (-(2**30) if negate else 2**30)) for v in q),
        153, -281, 16384, gyro, 211, -307, 0x89, 0x09, 0x76, 0xE3,
    )


class VendorPoseTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not shutil.which("clang"):
            raise unittest.SkipTest("Host clang unavailable")
        try:
            cls.vendor_root = find_vendor_root()
        except FileNotFoundError as exc:
            raise unittest.SkipTest(str(exc)) from exc

    def test_signed_q30_and_raw_gyro_word(self):
        packet = quaternion_packet(-34, gyro=-32768)
        positive = quaternion_packet(15, gyro=32767)
        negated = quaternion_packet(-34, gyro=-32768, negate=True)
        raw = reference_poses([packet, positive, negated], self.vendor_root)
        self.assertEqual([p[2] for p in raw], [-32768, 32767, -32768])
        self.assertAlmostEqual(raw[0][0], -34.002498626708984, places=5)
        self.assertAlmostEqual(raw[1][0], 15.001105308532715, places=5)
        self.assertEqual(raw[0], raw[2])
        self.assertEqual(raw[0][1], 0.0)

    def test_mixed_body_quaternion_and_packet_order(self):
        cases = [
            (0, 0, 0, 0),
            (63, -23, 135, -307),
            (-110, 42, -179, 127),
            (12.25, 10.125, -45, -1601),
            (-5, 71, 20, 2047),
        ]
        poses = reference_poses(
            (quaternion_packet(*values) for values in cases), self.vendor_root
        )
        # The actual vendor code uses 57.3 rather than exact 180/pi.
        scale = math.pi * 57.3 / 180.0
        for (roll, pitch, _, gyro), got in zip(cases, poses):
            self.assertAlmostEqual(roll * scale, got[0], delta=0.0002)
            self.assertAlmostEqual(pitch * scale, got[1], delta=0.0002)
            self.assertEqual(gyro, got[2])
        self.assertEqual(reference_poses([], self.vendor_root), [])

    def test_vendor_corruption_check_rejects_and_reports_packet_index(self):
        with self.assertRaisesRegex(ValueError, r"FIFO packet 2"):
            reference_poses([quaternion_packet(), bytes(32)], self.vendor_root)
        with self.assertRaisesRegex(ValueError, r"exactly 32 bytes"):
            reference_poses([bytes(31)], self.vendor_root)
        with self.assertRaisesRegex(ValueError, r"FIFO packet 1"):
            reference_poses([bytes([0xff]) * 32], self.vendor_root)

    def test_pose_rejects_nonfinite_vendor_asin(self):
        # Magnitude^2=1.03 passes the original Q14 norm check, but this
        # slightly oversized 90-degree pitch gives asin(x) with x > 1.
        q = round(math.sqrt(1.03 / 2) * 2**30)
        packet = struct.pack(">4i6h4B", q, 0, q, 0, 0, 0, 0, 123, 0, 0, 0, 0, 0, 0)
        with self.assertRaisesRegex(ValueError, r"non-finite vendor pose.*1"):
            reference_poses([packet], self.vendor_root)

    def test_reference_checks_source_hash_before_running(self):
        # Exercise the mismatch check without changing any vendor file.
        with patch.dict(POSE_SOURCE_HASHES, {"User/MPU6050.c": "0" * 64}):
            with self.assertRaisesRegex(ValueError, "pose source hash mismatch for User/MPU6050.c"):
                reference_poses([quaternion_packet()], self.vendor_root)


if __name__ == "__main__":
    unittest.main()
