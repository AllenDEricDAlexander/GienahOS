//! Host-side generation of the optional Web Console assets.

use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    // The module is compiled only when web is selected. MQTT/OTA-only and
    // core firmware builds need no interpreter and contain no HTML assets.
    if env::var_os("CARGO_FEATURE_WEB").is_none() {
        return;
    }

    for file in [
        "assets/generate.py",
        "assets/head.html",
        "assets/login.html",
        "assets/password.html",
        "assets/dashboard.html",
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
    let status = command
        .status()
        .expect("Web asset generation requires Python 3.9+");
    assert!(status.success(), "Web asset generation failed: {status}");
}
