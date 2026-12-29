//! Execute the real Mac packet codec against the real car state machine.
//! The only simulated inputs are elapsed time, an upright IMU, a nominal
//! battery, simulated encoder phases, and successful pin checks. This test never opens a device.
#![cfg(target_os = "macos")]

use gienah_balance::{Controller, PhaseCounts, Sample};
use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};

#[test]
fn bidirectional_mac_link() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let executable = std::env::temp_dir().join(format!("gienah-link-{}", std::process::id()));
    assert!(Command::new("xcrun")
        .current_dir(root)
        .args([
            "swiftc",
            "server/balance/macos/Sources/Balance/Wire.swift",
            "server/balance/macos/Sources/Balance/BalanceStart.swift",
            "tools/verify/balance/balance_link.swift",
            "-o"
        ])
        .arg(&executable)
        .status()
        .unwrap()
        .success());
    let mut peer = Command::new(&executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut controller = Controller::new();
    let mut rx = [0; 40]; // two slots at 20 Hz, zero padding means simulated radio loss
    let mut diagnostic = None;
    let mut reports = 0;
    let mut phases = PhaseCounts::new();
    let mut encoders = [0u16; 2];
    phases.sample(0);
    for tick in 0..=4300 {
        let offset = (tick % 20) * 2;
        // Feed in fragments on each 5 ms tick, splitting every header and CRC.
        if controller.phase_target() == Some(0) {
            for state in [1, 3, 2, 0] {
                phases.sample(state);
            }
            controller.sample_phase(tick as u32 * 5, phases);
            encoders[0] = encoders[0].wrapping_add(4);
        }
        let sample = Sample {
            now_ms: tick as u32 * 5,
            accel_mg: [0, 0, 1000],
            gyro_mdps: [0; 3],
            encoders,
            battery_mv: 11760,
            imu_ok: true,
            timing_ok: true,
            link_error: false,
        };
        let output = controller.step(
            sample,
            if tick == 0 {
                &[]
            } else if offset == 0 {
                &rx[38..]
            } else {
                &rx[offset - 2..offset]
            },
        );
        if controller.checking_jog() {
            if let Some(report) = controller.observe_jog(sample, true) {
                assert!(diagnostic.replace(report).is_none());
            }
        }
        assert_eq!(output.telemetry.is_some(), tick % 20 == 0);
        if let Some(report) = output.telemetry {
            peer.stdin.as_mut().unwrap().write_all(&report).unwrap();
            assert_eq!(diagnostic.is_some(), matches!(tick, 460 | 1200 | 2220));
            if let Some(d) = diagnostic.take() {
                peer.stdin.as_mut().unwrap().write_all(&d).unwrap();
                if tick == 2220 {
                    peer.stdin
                        .as_mut()
                        .unwrap()
                        .write_all(&phases.report(&d))
                        .unwrap();
                }
                reports += 1;
            }
            // Drain the optional recovery side band every time. In this
            // pipe harness a zero-filled slot denotes no extra frame.
            let extra = controller
                .recovery_report()
                .or_else(|| controller.recovery_diagnostics())
                .unwrap_or([0; 24]);
            peer.stdin.as_mut().unwrap().write_all(&extra).unwrap();
            if let Err(e) = peer.stdout.as_mut().unwrap().read_exact(&mut rx) {
                panic!(
                    "Swift peer error at tick {tick}: {e}, report {report:?}, status {:?}",
                    peer.wait()
                );
            }
        }
    }
    assert_eq!(reports, 3);
    drop(peer.stdin.take());
    let status = peer.wait().unwrap();
    std::fs::remove_file(executable).unwrap();
    assert!(status.success());
}
