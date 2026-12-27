//! Opt-in diagnostics and file access on the Z400's removable TF card.
//! Generic GPIO excludes PC8..PC12 and PD2, DMA2 channel 4 belongs to SDIO.
//! Reinitialize the medium on each command to avoid stale state after removal.

use core::{cell::RefCell, fmt::Write};
use gienah_fat::{
    Block, BlockCount, BlockDevice, BlockIdx, FatRoot, ShortFileName, TimeSource, Timestamp,
};
use gienah_hal::HalError;
use gienah_os::{
    cell::SyncCell,
    kernel::{delay_ms, tick_count, KernelError},
    shell,
};
use gienah_stm32f1_hal::{
    dma2::SdioChannel,
    sdio::{CardInfo, Stm32Sdio},
    stm32f1xx_hal::pac,
    Stm32Clock,
};

static CARD: SyncCell<Option<Stm32Sdio>> = SyncCell::new(None);
const COMMAND_BUDGET_MS: u32 = 4_500;
const MAX_APPEND_BYTES: usize = 40; // fits the shell's 128-character line
const MAX_READ_BYTES: usize = 128;
const LIST_PAGE: u32 = 16;

pub(super) fn attach(
    sdio: pac::SDIO,
    dma: SdioChannel,
    clock: Stm32Clock,
) -> Result<(), KernelError> {
    let buffer = cortex_m::singleton!(: [u32; 128] = [0; 128]).ok_or(KernelError::NoFreeSlots)?;
    CARD.try_with(|slot| {
        *slot = Some(Stm32Sdio::new(
            sdio, dma, clock, buffer, tick_count, delay_ms,
        ));
    })
    .ok_or(KernelError::WouldBlock)?;
    shell::register_command("tf", "info | ls [skip] | stat NAME | create NAME | read NAME OFFSET COUNT | append NAME OFFSET HEX | log TEXT", command)
}

struct CardDevice<'a> {
    card: RefCell<&'a mut Stm32Sdio>,
    info: CardInfo,
    started: u32,
}

impl CardDevice<'_> {
    fn check(&self, start: BlockIdx, count: usize) -> Result<(), HalError> {
        let count = u32::try_from(count).map_err(|_| HalError::InvalidChannel)?;
        if start
            .0
            .checked_add(count)
            .map_or(true, |end| end > self.info.blocks)
        {
            return Err(HalError::InvalidChannel);
        }
        self.deadline()
    }

    fn deadline(&self) -> Result<(), HalError> {
        if tick_count().wrapping_sub(self.started) >= COMMAND_BUDGET_MS {
            Err(HalError::Timeout)
        } else {
            Ok(())
        }
    }
}

impl BlockDevice for CardDevice<'_> {
    type Error = HalError;

    fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
        Ok(BlockCount(self.info.blocks))
    }

    fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), Self::Error> {
        self.check(start, blocks.len())?;
        let mut card = self.card.try_borrow_mut().map_err(|_| HalError::Busy)?;
        for (index, block) in blocks.iter_mut().enumerate() {
            self.deadline()?;
            card.read_block(start.0 + index as u32, &mut block.contents)?;
        }
        Ok(())
    }

    fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), Self::Error> {
        self.check(start, blocks.len())?;
        let mut card = self.card.try_borrow_mut().map_err(|_| HalError::Busy)?;
        for (index, block) in blocks.iter().enumerate() {
            self.deadline()?;
            card.write_block(start.0 + index as u32, &block.contents)?;
        }
        Ok(())
    }
}

struct PanelTime;

impl TimeSource for PanelTime {
    fn get_timestamp(&self) -> Timestamp {
        if let Some(time) = super::panel::live().panel.datetime {
            if (1980..=2107).contains(&time.year) {
                if let Ok(timestamp) = Timestamp::from_calendar(
                    time.year,
                    time.month,
                    time.day,
                    time.hour,
                    time.minute,
                    time.second,
                ) {
                    return timestamp;
                }
            }
        }
        // FAT has no representation of an unknown time. Its epoch indicates
        // that the panel clock was unsynchronized when the file was changed.
        Timestamp {
            year_since_1970: 10,
            zero_indexed_month: 0,
            zero_indexed_day: 0,
            hours: 0,
            minutes: 0,
            seconds: 0,
        }
    }
}

enum Command<'a> {
    Info,
    List(u32),
    Stat(&'a str),
    Create(&'a str),
    Read(&'a str, u32, usize),
    Append(&'a str, u32, &'a str),
    Log(&'a str),
}

impl<'a> Command<'a> {
    fn parse(args: &'a str) -> Option<Self> {
        let args = args.trim();
        if let Some(text) = args.strip_prefix("log ") {
            return (!text.trim().is_empty()).then_some(Self::Log(text));
        }
        let mut parts = args.split_whitespace();
        let value = match parts.next()? {
            "info" => Self::Info,
            "ls" => Self::List(match parts.next() {
                Some(skip) => skip.parse().ok()?,
                None => 0,
            }),
            "stat" => Self::Stat(parts.next()?),
            "create" => Self::Create(parts.next()?),
            "read" => {
                let name = parts.next()?;
                let offset = parts.next()?.parse().ok()?;
                let count: usize = parts.next()?.parse().ok()?;
                if count == 0 || count > MAX_READ_BYTES {
                    return None;
                }
                Self::Read(name, offset, count)
            }
            "append" => {
                let name = parts.next()?;
                let offset = parts.next()?.parse().ok()?;
                let hex = parts.next()?;
                if hex.is_empty()
                    || hex.len() % 2 != 0
                    || hex.len() > MAX_APPEND_BYTES * 2
                    || !hex.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return None;
                }
                Self::Append(name, offset, hex)
            }
            _ => return None,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(value)
    }
}

fn command(args: &str, out: &mut dyn Write) {
    let Some(operation) = Command::parse(args) else {
        let _ = writeln!(out, "tf info | ls [skip] | stat NAME | create NAME | read NAME OFFSET COUNT(1..128) | append NAME OFFSET HEX(1..40 bytes) | log TEXT");
        return;
    };
    if CARD
        .try_with(|slot| {
            let Some(card) = slot.as_mut() else {
                let _ = writeln!(out, "TF offline");
                return;
            };
            let started = tick_count();
            let info = match card.initialize() {
                Ok(info) => info,
                Err(error) => {
                    let _ = writeln!(out, "TF probe failed: {:?}", error);
                    return;
                }
            };
            if matches!(operation, Command::Info) {
                let _ = writeln!(
                    out,
                    "TF blocks={} block_bytes=512 high_capacity={} write_protected={}",
                    info.blocks, info.high_capacity, info.write_protected
                );
            }
            {
                let device = CardDevice {
                    card: RefCell::new(card),
                    info,
                    started,
                };
                let result =
                    FatRoot::new(device, PanelTime).and_then(|fs| run(&fs, operation, out));
                if let Err(error) = result {
                    let _ = writeln!(out, "TF FAT error: {:?}", error);
                }
            }
            card.shutdown();
        })
        .is_none()
    {
        let _ = writeln!(out, "TF busy");
    }
}

fn run(
    fs: &FatRoot<CardDevice<'_>, PanelTime>,
    operation: Command<'_>,
    out: &mut dyn Write,
) -> Result<(), gienah_fat::Error<HalError>> {
    match operation {
        Command::Info => {
            fs.check()?;
            let _ = writeln!(
                out,
                "TF FAT16/32 ready (MBR partition 1, root 8.3 filenames)"
            );
        }
        Command::List(skip) => {
            let mut count = 0u32;
            fs.list(|entry| {
                if count >= skip && count - skip < LIST_PAGE {
                    print_name(out, &entry.name);
                    let _ = writeln!(
                        out,
                        " {}{}",
                        entry.size,
                        if entry.attributes.is_directory() {
                            " dir"
                        } else {
                            ""
                        }
                    );
                }
                count = count.saturating_add(1);
            })?;
            let _ = writeln!(out, "TF entries={}", count);
        }
        Command::Stat(name) => {
            let entry = fs.stat(name)?;
            print_name(out, &entry.name);
            let _ = writeln!(
                out,
                " {} bytes{}",
                entry.size,
                if entry.attributes.is_directory() {
                    " dir"
                } else {
                    ""
                }
            );
        }
        Command::Create(name) => {
            fs.create(name)?;
            let _ = writeln!(out, "TF created {} bytes=0", name);
        }
        Command::Read(name, offset, count) => {
            let mut bytes = [0; MAX_READ_BYTES];
            let count = fs.read_at(name, offset, &mut bytes[..count])?;
            let _ = write!(out, "TF data offset={} bytes={} hex=", offset, count);
            for byte in &bytes[..count] {
                let _ = write!(out, "{:02x}", byte);
            }
            let _ = writeln!(out);
        }
        Command::Append(name, offset, hex) => {
            let mut bytes = [0; MAX_APPEND_BYTES];
            for (byte, pair) in bytes.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
                // The command parser already validated each digit.
                let nibble = |digit: u8| {
                    if digit.is_ascii_digit() {
                        digit - b'0'
                    } else {
                        digit.to_ascii_lowercase() - b'a' + 10
                    }
                };
                *byte = nibble(pair[0]) << 4 | nibble(pair[1]);
            }
            let length = fs.append_at(name, offset, &bytes[..hex.len() / 2])?;
            let _ = writeln!(out, "TF appended {} bytes={}", name, length);
        }
        Command::Log(text) => {
            let mut record = [0; 129];
            if text.len() >= record.len() {
                return Err(gienah_fat::Error::Device(HalError::InvalidChannel));
            }
            record[..text.len()].copy_from_slice(text.as_bytes());
            record[text.len()] = b'\n';
            let length = fs.append_log("PANEL.LOG", &record[..text.len() + 1])?;
            let _ = writeln!(out, "TF PANEL.LOG bytes={}", length);
        }
    }
    Ok(())
}

fn print_name(out: &mut dyn Write, name: &ShortFileName) {
    let safe = |byte: u8| {
        if byte.is_ascii_graphic() {
            char::from(byte)
        } else {
            '?'
        }
    };
    // A malformed/removable medium can contain control characters in a
    // directory entry. Keep the shell's terminal state intact.
    for &byte in name.base_name() {
        let _ = out.write_char(safe(byte));
    }
    if !name.extension().is_empty() {
        let _ = out.write_char('.');
        for &byte in name.extension() {
            let _ = out.write_char(safe(byte));
        }
    }
}
