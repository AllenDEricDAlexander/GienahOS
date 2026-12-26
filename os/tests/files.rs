#![cfg(feature = "fs")]

use gienah_os::fs::{Error, Mode, Volume, FILES, FILE_BYTES, NAME_BYTES};
use gienah_os::hal::{FlashStorage, HalError};

const SECTOR: usize = if cfg!(feature = "large-files") {
    4096
} else {
    512
};
const START: usize = 4 * SECTOR;
// Header, fixed records, and the durable intent marker.
const PROGRAM_BYTES: usize = 16 + FILES * (4 + NAME_BYTES + FILE_BYTES) + 8;

#[derive(Clone)]
struct Flash {
    bytes: [u8; 6 * SECTOR],
    fail_after: Option<usize>,
    ignore_write: bool,
}

impl Flash {
    fn blank() -> Self {
        let mut bytes = [0xff; 6 * SECTOR];
        bytes[..START].fill(0x55);
        Self {
            bytes,
            fail_after: None,
            ignore_write: false,
        }
    }
}

impl FlashStorage for Flash {
    fn driver_name(&self) -> &'static str {
        "fake"
    }
    fn sector_size(&self) -> u32 {
        SECTOR as u32
    }
    fn flash_capacity_bytes(&self) -> u32 {
        self.bytes.len() as u32
    }
    fn config_sector_offsets(&self) -> (u32, u32) {
        (SECTOR as u32, 2 * SECTOR as u32)
    }
    fn ota_region(&self) -> (u32, u32) {
        (3 * SECTOR as u32, SECTOR as u32)
    }
    fn file_sectors(&self) -> Option<(u32, u32)> {
        Some((START as u32, (START + SECTOR) as u32))
    }

    fn read(&mut self, at: u32, dst: &mut [u8]) -> Result<(), HalError> {
        dst.copy_from_slice(&self.bytes[at as usize..at as usize + dst.len()]);
        Ok(())
    }
    fn erase_sector(&mut self, at: u32) -> Result<(), HalError> {
        assert!(at as usize >= START && at as usize % SECTOR == 0);
        self.bytes[at as usize..at as usize + SECTOR].fill(0xff);
        Ok(())
    }
    fn write(&mut self, at: u32, src: &[u8]) -> Result<(), HalError> {
        assert!(at as usize >= START);
        if self.ignore_write {
            return Ok(());
        }
        for (a, b) in self.bytes[at as usize..].iter_mut().zip(src) {
            if let Some(left) = &mut self.fail_after {
                if *left == 0 {
                    return Err(HalError::ProtocolError);
                }
                *left -= 1;
            }
            *a &= b;
        }
        Ok(())
    }
}

fn save(fs: &mut Volume, contents: &[u8]) {
    let f = fs.open("/state", Mode::Truncate).unwrap();
    fs.write(f, contents).unwrap();
    fs.close(f).unwrap();
}

fn load(flash: &mut Flash) -> Vec<u8> {
    let mut restored = Volume::new();
    restored.mount_flash(flash).unwrap();
    let g = restored.open("/state", Mode::Read).unwrap();
    let mut buf = [0; FILE_BYTES];
    let len = restored.read(g, &mut buf).unwrap();
    restored.close(g).unwrap();
    buf[..len].to_vec()
}

#[test]
fn handles_cursors_and_unmount_are_checked() {
    let mut fs = Volume::new();
    assert_eq!(fs.open("/state", Mode::Read), Err(Error::NotMounted));
    fs.mount_ram().unwrap();
    for invalid in ["/", "/../other", "/.", "..", "abc", "/a/b"] {
        assert_eq!(fs.open(invalid, Mode::Write), Err(Error::BadPath));
    }
    let h = fs.open("/state", Mode::Write).unwrap();
    fs.write(h, b"ABCDE").unwrap();
    fs.seek(h, 1).unwrap();
    fs.write(h, b"xy").unwrap();
    assert_eq!(fs.write(h, &[0; FILE_BYTES]), Err(Error::NoSpace));
    assert_eq!(fs.unmount(), Err(Error::Busy));
    fs.close(h).unwrap();
    assert_eq!(fs.unmount(), Err(Error::Dirty));
    fs.sync().unwrap();
    let a = fs.open("/state", Mode::Read).unwrap();
    let b = fs.open("/state", Mode::Read).unwrap();
    assert_eq!(fs.close(h), Err(Error::BadHandle));
    assert_eq!(fs.open("/state", Mode::Truncate), Err(Error::Busy));
    assert_eq!(fs.remove("/state"), Err(Error::Busy));
    assert_eq!(fs.write(a, b"X"), Err(Error::ReadOnly));
    let mut data = [0; 5];
    assert_eq!(fs.read(a, &mut data), Ok(5));
    assert_eq!(&data, b"AxyDE");
    assert_eq!(fs.read(a, &mut data), Ok(0));
    assert_eq!(fs.read(b, &mut data), Ok(5));
    assert_eq!(fs.seek(b, 6), Err(Error::OutOfBounds));
    fs.close(a).unwrap();
    fs.close(b).unwrap();
    fs.remove("/state").unwrap();
    fs.sync().unwrap();
    fs.unmount().unwrap();
}

#[test]
fn handles_are_bound_to_their_mount_even_across_independent_volumes() {
    let mut a = Volume::new();
    let mut b = Volume::new();
    a.mount_ram().unwrap();
    b.mount_ram().unwrap();
    let handle_a = a.open("/a", Mode::Write).unwrap();
    let handle_b = b.open("/b", Mode::Write).unwrap();
    assert_eq!(b.write(handle_a, b"wrong volume"), Err(Error::BadHandle));
    assert_eq!(a.close(handle_b), Err(Error::BadHandle));
    b.close(handle_b).unwrap();
    b.sync().unwrap();
    b.unmount().unwrap();
    b.mount_ram().unwrap();
    let new = b.open("/new", Mode::Write).unwrap();
    assert_eq!(b.close(handle_b), Err(Error::BadHandle));
    b.close(new).unwrap();
    a.close(handle_a).unwrap();
}

#[test]
fn global_volume_guard_prevents_native_task_exit_and_reentrant_access() {
    use gienah_os::kernel::{self, scheduler, KernelError};
    scheduler::test_reset_kernel();
    let task = kernel::spawn("file", 3, 512, |_| {}, core::ptr::null_mut()).unwrap();
    assert_eq!(scheduler::test_start_simulated(), task);
    gienah_os::fs::with(|_| {
        assert_eq!(
            kernel::try_exit_current_task(),
            Err(KernelError::WouldBlock)
        );
        assert_eq!(gienah_os::fs::with(|_| Ok(())), Err(Error::Busy));
        Ok(())
    })
    .unwrap();
    assert_eq!(gienah_os::fs::with(|_| Ok(())), Ok(()));
    assert_eq!(kernel::try_exit_current_task(), Ok(()));
    scheduler::test_reset_kernel();
}

#[test]
fn loss_at_every_program_byte_preserves_committed_state() {
    let mut flash = Flash::blank();
    let mut fs = Volume::new();
    fs.mount_flash(&mut flash).unwrap();
    save(&mut fs, b"old");
    fs.sync_flash(&mut flash).unwrap();
    for cut in 0..PROGRAM_BYTES {
        let mut media = flash.clone();
        let mut fs = Volume::new();
        fs.mount_flash(&mut media).unwrap();
        save(&mut fs, b"new");
        media.fail_after = Some(cut);
        assert_eq!(fs.sync_flash(&mut media), Err(Error::Media));
        assert_eq!(load(&mut media), b"old");
        assert!(media.bytes[..START].iter().all(|b| *b == 0x55));
    }
    save(&mut fs, b"next");
    flash.ignore_write = true;
    assert_eq!(fs.sync_flash(&mut flash), Err(Error::Media));
    assert_eq!(fs.unmount(), Err(Error::Dirty));
    flash.ignore_write = false;
    fs.sync_flash(&mut flash).unwrap();
    assert_eq!(load(&mut flash), b"next");
    flash.bytes[START + SECTOR + 40] ^= 1;
    assert_eq!(load(&mut flash), b"old");
    flash.bytes[START + 40] ^= 1;
    let original = flash.bytes;
    assert_eq!(Volume::new().mount_flash(&mut flash), Err(Error::Corrupt));
    assert_eq!(flash.bytes, original);
}

#[test]
fn first_commit_recovery_at_every_program_byte_preserves_the_empty_volume() {
    for cut in 0..PROGRAM_BYTES {
        let mut media = Flash::blank();
        let mut fs = Volume::new();
        fs.mount_flash(&mut media).unwrap();
        save(&mut fs, b"first");
        media.fail_after = Some(cut);
        assert_eq!(fs.sync_flash(&mut media), Err(Error::Media), "cut {cut}");

        // Simulate power loss and a fresh mount. No complete commit exists
        // yet, so the previously empty volume is still empty, and usable.
        media.fail_after = None;
        let mut reopened = Volume::new();
        reopened.mount_flash(&mut media).unwrap();
        assert_eq!(
            reopened.open("/state", Mode::Read),
            Err(Error::NotFound),
            "cut {cut}"
        );
        save(&mut reopened, b"recovered");
        reopened.sync_flash(&mut media).unwrap();
        assert_eq!(load(&mut media), b"recovered");
        assert!(media.bytes[..START].iter().all(|b| *b == 0x55));
    }
}

#[test]
fn first_commit_can_be_retried_in_place_after_a_program_failure() {
    let mut media = Flash::blank();
    let mut fs = Volume::new();
    fs.mount_flash(&mut media).unwrap();
    save(&mut fs, b"pending");
    media.fail_after = Some(PROGRAM_BYTES / 2);
    assert_eq!(fs.sync_flash(&mut media), Err(Error::Media));
    assert_eq!(fs.unmount(), Err(Error::Dirty));
    media.fail_after = None;
    fs.sync_flash(&mut media).unwrap();
    assert_eq!(load(&mut media), b"pending");
}

#[test]
fn foreign_sector_data_is_not_mistaken_for_an_incomplete_first_commit() {
    // Unknown writes inside the candidate payload, in the intent location,
    // and even in the unused tail must never be treated as blank media.
    for offset in [START + 40, START + PROGRAM_BYTES - 1, START + SECTOR - 1] {
        let mut media = Flash::blank();
        media.bytes[offset] = 0;
        let original = media.bytes;
        assert_eq!(Volume::new().mount_flash(&mut media), Err(Error::Corrupt));
        assert_eq!(media.bytes, original);
    }
    let mut media = Flash::blank();
    let mut fs = Volume::new();
    fs.mount_flash(&mut media).unwrap();
    save(&mut fs, b"pending");
    media.bytes[START + SECTOR - 1] = 0;
    let original = media.bytes;
    assert_eq!(fs.sync_flash(&mut media), Err(Error::Corrupt));
    assert_eq!(media.bytes, original);
}

#[test]
fn recognized_commits_do_not_authorize_erasing_foreign_inactive_data() {
    let mut media = Flash::blank();
    let mut fs = Volume::new();
    fs.mount_flash(&mut media).unwrap();
    save(&mut fs, b"old");
    fs.sync_flash(&mut media).unwrap();
    // An alien payload in the unused inactive sector is preserved. It
    // does not prevent reading our previously committed active record.
    media.bytes[START + SECTOR + 40] = 0x12;
    assert_eq!(load(&mut media), b"old");
    save(&mut fs, b"next");
    let original = media.bytes;
    assert_eq!(fs.sync_flash(&mut media), Err(Error::Corrupt));
    assert_eq!(media.bytes, original);
}

#[test]
fn legacy_commit_is_readable_and_foreign_tail_is_preserved() {
    let mut media = Flash::blank();
    let mut fs = Volume::new();
    fs.mount_flash(&mut media).unwrap();
    save(&mut fs, b"legacy");
    fs.sync_flash(&mut media).unwrap();
    // A v1 record written before the intent marker was added contains the
    // same header, checksum and data, followed by erased bytes.
    media.bytes[START + PROGRAM_BYTES - 8..START + PROGRAM_BYTES].fill(0xff);
    assert_eq!(load(&mut media), b"legacy");

    let mut damaged = media.clone();
    damaged.bytes[START + 40] ^= 1;
    assert_eq!(Volume::new().mount_flash(&mut damaged), Err(Error::Corrupt));

    // Do not erase unknown data in the tail of an otherwise valid former
    // commit when alternating back to that sector.
    media.bytes[START + SECTOR - 1] = 0x12;
    save(&mut fs, b"second");
    fs.sync_flash(&mut media).unwrap();
    save(&mut fs, b"third");
    let original = media.bytes;
    assert_eq!(fs.sync_flash(&mut media), Err(Error::Corrupt));
    assert_eq!(media.bytes, original);
    assert_eq!(load(&mut media), b"second");
}

#[test]
fn failed_writes_cannot_replace_unreadable_media() {
    let mut media = Flash::blank();
    let mut fs = Volume::new();
    fs.mount_flash(&mut media).unwrap();
    save(&mut fs, b"new");
    media.bytes[START] = 0;
    let original = media.bytes;
    assert_eq!(fs.sync_flash(&mut media), Err(Error::Corrupt));
    assert_eq!(media.bytes, original);
}

#[test]
fn replacing_identical_contents_and_rejected_appends_do_not_dirty_flash() {
    let mut flash = Flash::blank();
    let mut fs = Volume::new();
    fs.mount_flash(&mut flash).unwrap();
    fs.put("/state", b"abc", false).unwrap();
    fs.put("/state", b"def", true).unwrap();
    fs.sync_flash(&mut flash).unwrap();
    let committed = flash.bytes;
    fs.put("/state", b"abcdef", false).unwrap();
    assert_eq!(
        fs.put("/state", &[0; FILE_BYTES], true),
        Err(Error::NoSpace)
    );
    assert_eq!(
        fs.put("/missing", &[0; FILE_BYTES + 1], false),
        Err(Error::NoSpace)
    );
    assert_eq!(fs.open("/missing", Mode::Read), Err(Error::NotFound));
    assert!(!fs.is_dirty());
    fs.sync_flash(&mut flash).unwrap();
    assert_eq!(flash.bytes, committed);
    assert_eq!(load(&mut flash), b"abcdef");
    fs.put("/state", b"x", false).unwrap();
    fs.sync_flash(&mut flash).unwrap();
    assert_eq!(load(&mut flash), b"x");
}

#[test]
fn each_file_can_reach_capacity_and_survive_a_fresh_mount() {
    let mut media = Flash::blank();
    let mut fs = Volume::new();
    fs.mount_flash(&mut media).unwrap();
    for i in 0..FILES {
        fs.put(&format!("/f{i}"), &[i as u8; FILE_BYTES], false)
            .unwrap();
    }
    assert_eq!(fs.put("/extra", b"full", false), Err(Error::NoSpace));
    fs.sync_flash(&mut media).unwrap();
    let mut restored = Volume::new();
    restored.mount_flash(&mut media).unwrap();
    for i in 0..FILES {
        let h = restored.open(&format!("/f{i}"), Mode::Read).unwrap();
        let mut out = [0; FILE_BYTES];
        assert_eq!(restored.read(h, &mut out), Ok(FILE_BYTES));
        assert_eq!(out, [i as u8; FILE_BYTES]);
        restored.close(h).unwrap();
    }
}

#[cfg(feature = "large-files")]
#[test]
fn upgrade_only_after_a_real_write_and_retain_legacy_fallback() {
    let mut nor = Flash::blank();
    let old = &mut nor.bytes[START..];
    old[..480].fill(0);
    old[..4].copy_from_slice(b"GNF1");
    old[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    old[8..12].copy_from_slice(&464u32.to_le_bytes());
    for (i, entry) in old[16..480].chunks_exact_mut(116).enumerate() {
        entry[0] = 1;
        entry[1] = 96;
        entry[4] = b'a' + i as u8;
        entry[20..].fill(i as u8 + 1);
    }
    // CRC of the v1 header and four full legacy records, computed by zlib.
    old[12..16].copy_from_slice(&0x5f786e64u32.to_le_bytes());
    let prior = nor.bytes;
    let mut fs = Volume::new();
    fs.mount_flash(&mut nor).unwrap();
    for (i, path) in ["/a", "/b", "/c", "/d"].iter().enumerate() {
        let h = fs.open(path, Mode::Read).unwrap();
        let mut buf = [0; 96];
        assert_eq!(fs.read(h, &mut buf), Ok(96));
        assert_eq!(buf, [i as u8 + 1; 96]);
        fs.close(h).unwrap();
    }
    fs.sync_flash(&mut nor).unwrap();
    assert_eq!(nor.bytes, prior);
    fs.put("/large", &[3; 232], false).unwrap();
    fs.sync_flash(&mut nor).unwrap();
    assert_eq!(&nor.bytes[..START + SECTOR], &prior[..START + SECTOR]);
    assert_eq!(&nor.bytes[START + SECTOR..START + SECTOR + 4], b"GNF2");
    fs.unmount().unwrap();
    fs.mount_flash(&mut nor).unwrap();
    let h = fs.open("/large", Mode::Read).unwrap();
    fs.close(h).unwrap();
    fs.unmount().unwrap();
    nor.bytes[START + SECTOR + 44] ^= 1;
    fs.mount_flash(&mut nor).unwrap();
    assert_eq!(fs.open("/large", Mode::Read), Err(Error::NotFound));
    assert!(fs.open("/d", Mode::Read).is_ok());
}
