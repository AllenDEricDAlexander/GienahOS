//! Host-side preflight using the very same read/validation code as the HAL.
use gienah_bootloader::esp8266::{
    validate_baremetal_eboot_update, validate_sdk_eboot_update, STAGING_OFFSET,
};
use std::{env, fs};

fn main() -> Result<(), String> {
    let args: Vec<_> = env::args().collect();
    if args.len() != 4 || !matches!(args[1].as_str(), "baremetal" | "sdk") {
        return Err("usage: verify_esp8266 <baremetal|sdk> <installed.bin> <staged.bin>".into());
    }
    let installed = fs::read(&args[2]).map_err(|e| format!("read installed: {e}"))?;
    let staged = fs::read(&args[3]).map_err(|e| format!("read staged: {e}"))?;
    let read = |address: u32, bytes: &mut [u8]| -> Result<(), &'static str> {
        let (source, offset) = if address < STAGING_OFFSET {
            (&installed, address)
        } else {
            (&staged, address - STAGING_OFFSET)
        };
        let start = offset as usize;
        let range = start..start.checked_add(bytes.len()).ok_or("range overflow")?;
        bytes.copy_from_slice(source.get(range).ok_or("range outside image")?);
        Ok(())
    };
    let length = u32::try_from(staged.len()).map_err(|e| e.to_string())?;
    let result = if args[1] == "sdk" {
        validate_sdk_eboot_update(read, STAGING_OFFSET, length)
    } else {
        validate_baremetal_eboot_update(read, STAGING_OFFSET, length)
    };
    result.map_err(|e| format!("invalid staged image: {e:?}"))?;
    println!("Valid {} ESP8266 staged image: {length} bytes", args[1]);
    Ok(())
}
