//! Host-side generation of Web Console assets.

use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=GIENAH_FIRMWARE_VERSION");

    println!("cargo:rerun-if-env-changed=GIENAH_DEVICE_ID");
    let device = env::var("GIENAH_DEVICE_ID").unwrap_or_else(|_| "esp8266-001".into());
    assert!(
        (1..=23).contains(&device.len())
            && device
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "GIENAH_DEVICE_ID must be 1..23 ASCII letters, digits, underscores or dashes"
    );
    println!("cargo:rustc-env=GIENAH_NODE_DEVICE_ID={device}");

    // Non-Web builds do not read the HTML sources or need a Python runtime.
    if env::var_os("CARGO_FEATURE_WEB").is_none() {
        return;
    }

    for file in [
        "assets/generate.py",
        "assets/head.html",
        "assets/login.html",
        "assets/password.html",
        "assets/dashboard.html",
        "assets/panel.html",
    ] {
        println!("cargo:rerun-if-changed={file}");
    }

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest dir"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output dir"));
    let mut command = Command::new("python3");
    command
        .current_dir(&manifest_dir)
        .arg("assets/generate.py")
        .arg("--assets")
        .arg(manifest_dir.join("assets"))
        .arg("--out")
        .arg(out_dir.join("web_assets.rs"));
    if env::var_os("CARGO_FEATURE_MQTT").is_some() {
        command.arg("--mqtt");
    }
    if env::var_os("CARGO_FEATURE_OTA").is_some() {
        command.arg("--ota");
    }
    if env::var_os("CARGO_FEATURE_PANEL_LINK").is_some() {
        command.arg("--panel-link");
    }
    let status = command
        .status()
        .expect("Web asset generation requires Python 3.9+");
    assert!(status.success(), "Web asset generation failed: {status}");
}
