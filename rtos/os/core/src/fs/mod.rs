//! Bounded, single-directory filesystem for small settings and diagnostic
//! records. No heap, no implicit erase, no disk access while holding an IRQ
//! mask. A RAM volume is volatile. The optional NOR backend commits a complete
//! snapshot to the alternate erase sector, with the commit marker written last.
pub mod journal;
mod nor;

use core::sync::atomic::{AtomicU32, Ordering};
use gienah_hal::FlashStorage;
use gienah_kernel::port;

use crate::{cell::SyncCell, storage};

// The ZE board has room for a full 4 KiB snapshot, while smaller
// targets keep the original 512-byte format and memory footprint.
pub const FILES: usize = if cfg!(feature = "large-files") { 16 } else { 4 };
pub const OPEN_FILES: usize = 4;
pub const NAME_BYTES: usize = 16;
pub const FILE_BYTES: usize = if cfg!(feature = "large-files") {
    232
} else {
    96
};
const ENTRY_BYTES: usize = 4 + NAME_BYTES + FILE_BYTES;
const VOLUME_BYTES: usize = ENTRY_BYTES * FILES;
const DATA: usize = 4 + NAME_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    NotMounted,
    Busy,
    BadPath,
    NotFound,
    NoSpace,
    ReadOnly,
    BadHandle,
    OutOfBounds,
    Dirty,
    Corrupt,
    Media,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Read,
    /// Open for reading/writing. Create if missing, otherwise preserve the data.
    Write,
    /// Create an empty file, truncating an existing file.
    Truncate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handle {
    slot: u8,
    generation: u32,
    mount: u32,
}

#[derive(Clone, Copy)]
struct Open {
    generation: u32,
    index: u8,
    cursor: u8,
    writable: bool,
    active: bool,
}

impl Open {
    const EMPTY: Self = Self {
        generation: 0,
        index: 0,
        cursor: 0,
        writable: false,
        active: false,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Medium {
    Ram,
    Flash,
}

pub struct Volume {
    medium: Option<Medium>,
    mount: u32,
    // Per entry: name length, content length, 2 reserved bytes, name, data.
    bytes: [u8; VOLUME_BYTES],
    handles: [Open; OPEN_FILES],
    dirty: bool,
    current: Option<nor::Commit>,
}

impl Default for Volume {
    fn default() -> Self {
        Self::new()
    }
}

impl Volume {
    pub const fn new() -> Self {
        Self {
            medium: None,
            mount: 0,
            bytes: [0; VOLUME_BYTES],
            handles: [Open::EMPTY; OPEN_FILES],
            dirty: false,
            current: None,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn medium(&self) -> Option<Medium> {
        self.medium
    }

    pub fn mount_ram(&mut self) -> Result<(), Error> {
        if self.medium.is_some() {
            return Err(Error::Busy);
        }
        self.mount = next_mount()?;
        self.bytes.fill(0);
        self.medium = Some(Medium::Ram);
        Ok(())
    }

    pub fn unmount(&mut self) -> Result<(), Error> {
        self.check_mounted()?;
        if self.handles.iter().any(|h| h.active) {
            return Err(Error::Busy);
        }
        if self.dirty {
            return Err(Error::Dirty);
        }
        self.medium = None;
        self.mount = 0;
        self.handles = [Open::EMPTY; OPEN_FILES];
        self.current = None;
        self.bytes.fill(0);
        Ok(())
    }

    fn check_mounted(&self) -> Result<(), Error> {
        self.medium.map(|_| ()).ok_or(Error::NotMounted)
    }

    fn filename(path: &str) -> Result<&str, Error> {
        let name = path.strip_prefix('/').ok_or(Error::BadPath)?;
        if !valid_name(name.as_bytes()) {
            return Err(Error::BadPath);
        }
        Ok(name)
    }

    fn entry(&self, index: usize) -> &[u8] {
        &self.bytes[index * ENTRY_BYTES..(index + 1) * ENTRY_BYTES]
    }

    fn entry_mut(&mut self, index: usize) -> &mut [u8] {
        &mut self.bytes[index * ENTRY_BYTES..(index + 1) * ENTRY_BYTES]
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        (0..FILES).find(|&i| {
            let e = self.entry(i);
            e[0] as usize == name.len() && &e[4..4 + name.len()] == name.as_bytes()
        })
    }

    pub fn list(&self, mut visit: impl FnMut(&str, usize)) -> Result<(), Error> {
        self.check_mounted()?;
        for e in self.bytes.chunks_exact(ENTRY_BYTES) {
            if e[0] != 0 {
                let name =
                    core::str::from_utf8(&e[4..4 + e[0] as usize]).map_err(|_| Error::Corrupt)?;
                visit(name, e[1] as usize);
            }
        }
        Ok(())
    }

    pub fn open(&mut self, path: &str, mode: Mode) -> Result<Handle, Error> {
        self.check_mounted()?;
        let name = Self::filename(path)?;
        let (slot, generation) = self
            .handles
            .iter()
            .enumerate()
            .find_map(|(i, h)| {
                if h.active {
                    None
                } else {
                    h.generation.checked_add(1).map(|g| (i, g))
                }
            })
            .ok_or(Error::NoSpace)?;
        let existing = self.lookup(name);
        let index = match existing {
            Some(i) => i,
            None if mode == Mode::Read => return Err(Error::NotFound),
            None => (0..FILES)
                .find(|&i| self.entry(i)[0] == 0)
                .ok_or(Error::NoSpace)?,
        };
        if self
            .handles
            .iter()
            .any(|h| h.active && h.index as usize == index && (h.writable || mode != Mode::Read))
        {
            return Err(Error::Busy);
        }
        if existing.is_none() || mode == Mode::Truncate {
            let e = self.entry_mut(index);
            e.fill(0);
            e[0] = name.len() as u8;
            e[4..4 + name.len()].copy_from_slice(name.as_bytes());
            self.dirty = true;
        }
        self.handles[slot] = Open {
            active: true,
            index: index as u8,
            cursor: 0,
            generation,
            writable: mode != Mode::Read,
        };
        Ok(Handle {
            slot: slot as u8,
            generation,
            mount: self.mount,
        })
    }

    fn resolve(&self, h: Handle) -> Result<Open, Error> {
        if h.mount != self.mount || self.medium.is_none() {
            return Err(Error::BadHandle);
        }
        self.handles
            .get(h.slot as usize)
            .copied()
            .filter(|f| f.active && f.generation == h.generation)
            .ok_or(Error::BadHandle)
    }

    pub fn read(&mut self, h: Handle, out: &mut [u8]) -> Result<usize, Error> {
        let f = self.resolve(h)?;
        let e = self.entry(f.index as usize);
        let pos = f.cursor as usize;
        let n = (e[1] as usize - pos).min(out.len());
        out[..n].copy_from_slice(&e[DATA + pos..DATA + pos + n]);
        self.handles[h.slot as usize].cursor += n as u8;
        Ok(n)
    }

    /// Writes are all-or-nothing. Extending beyond the capacity leaves both
    /// contents and cursor unchanged.
    pub fn write(&mut self, h: Handle, input: &[u8]) -> Result<usize, Error> {
        let f = self.resolve(h)?;
        if !f.writable {
            return Err(Error::ReadOnly);
        }
        let pos = f.cursor as usize;
        if input.len() > FILE_BYTES - pos {
            return Err(Error::NoSpace);
        }
        let end = pos + input.len();
        let e = self.entry_mut(f.index as usize);
        e[DATA + pos..DATA + end].copy_from_slice(input);
        e[1] = e[1].max(end as u8);
        self.handles[h.slot as usize].cursor = end as u8;
        self.dirty |= !input.is_empty();
        Ok(input.len())
    }

    pub fn seek(&mut self, h: Handle, position: usize) -> Result<(), Error> {
        let f = self.resolve(h)?;
        if position > self.entry(f.index as usize)[1] as usize {
            return Err(Error::OutOfBounds);
        }
        self.handles[h.slot as usize].cursor = position as u8;
        Ok(())
    }

    pub fn close(&mut self, h: Handle) -> Result<(), Error> {
        self.resolve(h)?;
        self.handles[h.slot as usize].active = false;
        Ok(())
    }

    /// Replace or append a complete buffer. Check capacity before creating or
    /// truncating a file. Repeating an identical replacement costs no erase.
    /// Call sync() to persist the changes, including after a failed sync.
    pub fn put(&mut self, path: &str, bytes: &[u8], append: bool) -> Result<(), Error> {
        self.check_mounted()?;
        let index = self.lookup(Self::filename(path)?);
        let len = index.map_or(0, |i| usize::from(self.entry(i)[1]));
        let pos = if append { len } else { 0 };
        if bytes.len() > FILE_BYTES - pos {
            return Err(Error::NoSpace);
        }
        let h = self.open(path, Mode::Write)?;
        let e = self.entry_mut(self.handles[h.slot as usize].index as usize);
        let end = pos + bytes.len();
        if end != len || &e[DATA + pos..DATA + end] != bytes {
            e[DATA + pos..DATA + end].copy_from_slice(bytes);
            e[DATA + end..].fill(0);
            e[1] = end as u8;
            self.dirty = true;
        }
        self.close(h)
    }

    pub fn remove(&mut self, path: &str) -> Result<(), Error> {
        self.check_mounted()?;
        let i = self.lookup(Self::filename(path)?).ok_or(Error::NotFound)?;
        if self
            .handles
            .iter()
            .any(|h| h.active && h.index as usize == i)
        {
            return Err(Error::Busy);
        }
        self.entry_mut(i).fill(0);
        self.dirty = true;
        Ok(())
    }

    pub fn sync(&mut self) -> Result<(), Error> {
        match self.medium {
            Some(Medium::Ram) => {
                self.dirty = false;
                Ok(())
            }
            Some(Medium::Flash) => on_flash(|media| self.sync_flash(media)),
            None => Err(Error::NotMounted),
        }
    }

    pub fn mount_default(&mut self) -> Result<(), Error> {
        // A missing or unrecognized external chip must not silently turn a
        // persistent volume into RAM. Explicit RAM builds keep their policy.
        if cfg!(feature = "flash-fs") {
            return on_flash(|media| self.mount_flash(media));
        }
        match storage::layout() {
            Ok(map) if map.files.is_some() => on_flash(|media| self.mount_flash(media)),
            Ok(_) | Err(gienah_hal::HalError::NotAttached) => self.mount_ram(),
            Err(_) => Err(Error::Media),
        }
    }
}

// A movable Volume cannot use its address as identity. Assign a
// monotonically increasing nonce on mount, with no reuse on overflow.
static LAST_MOUNT: AtomicU32 = AtomicU32::new(0);

fn next_mount() -> Result<u32, Error> {
    port::with_critical_section(|| {
        let mount = LAST_MOUNT
            .load(Ordering::Relaxed)
            .checked_add(1)
            .ok_or(Error::NoSpace)?;
        LAST_MOUNT.store(mount, Ordering::Relaxed);
        Ok(mount)
    })
}

fn valid_name(s: &[u8]) -> bool {
    !s.is_empty()
        && s.len() <= NAME_BYTES
        && s != b"."
        && s != b".."
        && s.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(*c, b'-' | b'.' | b'_'))
}

fn on_flash<T>(f: impl FnOnce(&mut dyn FlashStorage) -> Result<T, Error>) -> Result<T, Error> {
    storage::with_file_flash(|media| Ok(f(media))).map_err(|_| Error::Media)?
}

static SYSTEM: SyncCell<Volume> = SyncCell::new(Volume::new());
// In native task context retain a kernel ownership guard while reserving the
// volume. Explicit task exit is rejected until this guard is dropped. SDK
// and pre-scheduler calls still use the cell's nonblocking reservation.
static TASK_LOCK: gienah_kernel::Mutex<()> = gienah_kernel::Mutex::new(());

pub fn with<T>(f: impl FnOnce(&mut Volume) -> Result<T, Error>) -> Result<T, Error> {
    if port::in_interrupt() {
        return Err(Error::Busy);
    }
    let _task_guard = if gienah_kernel::current_task_id().is_some() {
        Some(TASK_LOCK.try_lock().map_err(|_| Error::Busy)?)
    } else {
        None
    };
    SYSTEM.try_with(f).ok_or(Error::Busy)?
}
