use core::fmt::Write;
use gienah_os_core::fs::*;

pub fn register_shell() -> Result<(), gienah_kernel::KernelError> {
    crate::shell::register_command(
        "fs",
        "info | ls | cat /file | write /file text | rm /file | sync | mount | unmount",
        command,
    )
}

fn command(args: &str, out: &mut dyn Write) {
    let (op, rest) = args.split_once(' ').unwrap_or((args, ""));
    let rest = rest.trim_start();
    let result = with(|fs| {
        match op {
            "write" => {
                let (path, text) = rest.split_once(' ').ok_or(Error::BadPath)?;
                if text.len() > FILE_BYTES {
                    return Err(Error::NoSpace);
                }
                let h = fs.open(path, Mode::Truncate)?;
                let result = fs.write(h, text.as_bytes());
                fs.close(h)?;
                let n = result?;
                fs.sync()?;
                let _ = writeln!(out, "Wrote {} B ({:?})", n, fs.medium().unwrap());
            }
            "cat" => {
                let h = fs.open(rest, Mode::Read)?;
                let mut bytes = [0; FILE_BYTES];
                let result = fs.read(h, &mut bytes);
                fs.close(h)?;
                let _ = writeln!(
                    out,
                    "{}",
                    core::str::from_utf8(&bytes[..result?]).unwrap_or("[binary]")
                );
            }
            "ls" => {
                fs.list(|name, len| {
                    let _ = writeln!(out, "/{} {} B", name, len);
                })?;
            }
            "rm" => {
                fs.remove(rest)?;
                fs.sync()?;
                let _ = writeln!(out, "Removed {}", rest);
            }
            "sync" => {
                fs.sync()?;
                let _ = writeln!(out, "Synced");
            }
            "mount" => {
                fs.mount_default()?;
                let _ = writeln!(out, "Mounted {:?}", fs.medium().unwrap());
            }
            "unmount" => {
                fs.unmount()?;
                let _ = writeln!(out, "Unmounted");
            }
            "" | "info" => {
                if let Some(medium) = fs.medium() {
                    let _ = writeln!(
                        out,
                        "FS {:?} dirty={} max_files={} max_bytes={}",
                        medium,
                        fs.is_dirty(),
                        FILES,
                        FILE_BYTES
                    );
                } else {
                    let _ = writeln!(out, "FS unmounted");
                }
            }
            _ => {
                let _ = writeln!(out, "fs info|ls|cat|write|rm|sync|mount|unmount");
            }
        }
        Ok(())
    });
    if let Err(e) = result {
        let _ = writeln!(out, "FS error: {:?}", e);
    }
}
