//! Sophgo / Cvitek `rtos_cmdqu` wire-compatible AMP hardware & simulated mailbox driver.
//!
//! Matches the 8-byte `cmdqu_t` ABI and `cvi_mailbox.h` register protocol used between Linux
//! (`C906B`, `CPU_LINUX = 1`) and RTOS (`C906L`, `CPU_RTOS = 2`) on CV1812H / SG200x SoCs.

use core::ptr;
use core::sync::atomic::{fence, Ordering};

use gienah_hal::HalError;

/// Number of hardware mailbox channels / 64-bit buffer slots (`0..8`).
pub const MAILBOX_CHANNELS: usize = 8;
/// Mailbox CPU endpoint index for Linux (`C906B` big core).
pub const CPU_LINUX: usize = 1;
/// Mailbox CPU endpoint index for RTOS (`C906L` little core).
pub const CPU_RTOS: usize = 2;

const MAX_CMD_ID: u8 = 0x7F;
const CMD_BLOCK_FLAG: u8 = 0x80;
const CHANNEL_MASK_8BIT: u32 = 0xFF;

/// `cpu_mbox_en[cpu]` register offset from `MAILBOX_REG_BASE` (`+0x00 + cpu * 4`).
#[inline]
pub const fn cpu_mbox_en_offset(cpu: usize) -> usize {
    cpu * 4
}

/// `cpu_mbox_int[cpu].cpu_mbox_int_clr` register offset (`+0x10 + cpu * 0x10 + 0x00`).
#[inline]
pub const fn cpu_mbox_int_clr_offset(cpu: usize) -> usize {
    0x10 + cpu * 0x10
}

/// `cpu_mbox_int[cpu].cpu_mbox_int_mask` register offset (`+0x10 + cpu * 0x10 + 0x04`).
#[inline]
pub const fn cpu_mbox_int_mask_offset(cpu: usize) -> usize {
    0x10 + cpu * 0x10 + 0x04
}

/// `cpu_mbox_int[cpu].cpu_mbox_int_int` register offset (`+0x10 + cpu * 0x10 + 0x08`).
#[inline]
pub const fn cpu_mbox_int_int_offset(cpu: usize) -> usize {
    0x10 + cpu * 0x10 + 0x08
}

/// `cpu_mbox_int[cpu].cpu_mbox_int_raw` register offset (`+0x10 + cpu * 0x10 + 0x0C`).
#[inline]
pub const fn cpu_mbox_int_raw_offset(cpu: usize) -> usize {
    0x10 + cpu * 0x10 + 0x0C
}

/// `mbox_set` doorbell trigger register offset (`+0x60`).
pub const MBOX_SET_OFFSET: usize = 0x60;
/// `mbox_status` global channel status register offset (`+0x70`).
pub const MBOX_STATUS_OFFSET: usize = 0x70;

/// Exact 8-byte wire representation of Sophgo/Cvitek `struct cmdqu_t`.
///
/// Layout (little-endian 64-bit slot in `MAILBOX_REG_BUFF`):
/// - Byte 0: `ip_id`
/// - Byte 1: `cmd_id` in bits `0..=6` (`0..=0x7F`), `block` flag in bit `7`
/// - Byte 2: `linux_valid` (`1` when originated by Linux)
/// - Byte 3: `rtos_valid` (`1` when originated by RTOS)
/// - Bytes 4..=7: `param_ptr` (32-bit physical DDR address or inline 32-bit scalar payload)
#[repr(C, align(8))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CmdQuPacket {
    pub ip_id: u8,
    cmd_block: u8,
    pub linux_valid: u8,
    pub rtos_valid: u8,
    pub param_ptr: u32,
}

const _: () = assert!(core::mem::size_of::<CmdQuPacket>() == 8);
const _: () = assert!(core::mem::align_of::<CmdQuPacket>() == 8);

impl CmdQuPacket {
    /// Construct an RTOS-originated `cmdqu_t` packet (`rtos_valid = 1`, `linux_valid = 0`).
    ///
    /// Returns `Err(HalError::InvalidChannel)` if `cmd_id > 0x7F`.
    pub fn new_rtos(ip_id: u8, cmd_id: u8, block: bool, param_ptr: u32) -> Result<Self, HalError> {
        if cmd_id > MAX_CMD_ID {
            return Err(HalError::InvalidChannel);
        }
        let cmd_block = (cmd_id & MAX_CMD_ID) | if block { CMD_BLOCK_FLAG } else { 0 };
        Ok(Self {
            ip_id,
            cmd_block,
            linux_valid: 0,
            rtos_valid: 1,
            param_ptr,
        })
    }

    /// Construct a Linux-originated `cmdqu_t` packet (`linux_valid = 1`, `rtos_valid = 0`).
    ///
    /// Returns `Err(HalError::InvalidChannel)` if `cmd_id > 0x7F`.
    pub fn new_linux(ip_id: u8, cmd_id: u8, block: bool, param_ptr: u32) -> Result<Self, HalError> {
        if cmd_id > MAX_CMD_ID {
            return Err(HalError::InvalidChannel);
        }
        let cmd_block = (cmd_id & MAX_CMD_ID) | if block { CMD_BLOCK_FLAG } else { 0 };
        Ok(Self {
            ip_id,
            cmd_block,
            linux_valid: 1,
            rtos_valid: 0,
            param_ptr,
        })
    }

    /// Extract 7-bit command identifier (`0..=0x7F`).
    #[inline]
    pub const fn cmd_id(&self) -> u8 {
        self.cmd_block & MAX_CMD_ID
    }

    /// Return `true` when bit 7 (`block`) is set.
    #[inline]
    pub const fn is_blocking(&self) -> bool {
        (self.cmd_block & CMD_BLOCK_FLAG) != 0
    }

    /// Pack into a little-endian 64-bit word matching a `MAILBOX_REG_BUFF` slot.
    #[inline]
    pub const fn to_raw_u64(&self) -> u64 {
        (self.ip_id as u64)
            | ((self.cmd_block as u64) << 8)
            | ((self.linux_valid as u64) << 16)
            | ((self.rtos_valid as u64) << 24)
            | ((self.param_ptr as u64) << 32)
    }

    /// Unpack a little-endian 64-bit `MAILBOX_REG_BUFF` slot into [`CmdQuPacket`].
    #[inline]
    pub const fn from_raw_u64(raw: u64) -> Self {
        Self {
            ip_id: (raw & 0xFF) as u8,
            cmd_block: ((raw >> 8) & 0xFF) as u8,
            linux_valid: ((raw >> 16) & 0xFF) as u8,
            rtos_valid: ((raw >> 24) & 0xFF) as u8,
            param_ptr: (raw >> 32) as u32,
        }
    }
}

/// Cumulative packet & contention telemetry counters for [`Cv1812hMailbox`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MailboxStats {
    pub tx_packets: u32,
    pub rx_packets: u32,
    pub sim_injected: u32,
    pub busy_errors: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimSlot {
    Free,
    ToLinux(CmdQuPacket),
    ToRtos(CmdQuPacket),
}

#[derive(Debug, Clone)]
enum MailboxBackend {
    Hardware { reg_base: usize, buff_base: usize },
    Simulated { slots: [SimSlot; MAILBOX_CHANNELS] },
}

#[inline]
fn read_reg32(addr: usize) -> u32 {
    // SAFETY: Caller configured `reg_base` to a 4-byte aligned Cvitek mailbox register block
    // (or an aligned mock MMIO array in unit tests).
    unsafe { ptr::read_volatile(addr as *const u32) }
}

#[inline]
fn write_reg32(addr: usize, val: u32) {
    // SAFETY: Caller configured `reg_base` to a 4-byte aligned Cvitek mailbox register block
    // (or an aligned mock MMIO array in unit tests).
    unsafe {
        ptr::write_volatile(addr as *mut u32, val);
    }
}

#[inline]
fn read_slot64(buff_base: usize, channel: usize) -> u64 {
    let addr = buff_base + channel * 8;
    // SAFETY: `buff_base` is 8-byte aligned (`0x0190_0400` on CV1812H or `[u64; 8]` in tests)
    // and `channel < MAILBOX_CHANNELS`.
    unsafe { ptr::read_volatile(addr as *const u64) }
}

#[inline]
fn write_slot64(buff_base: usize, channel: usize, val: u64) {
    let addr = buff_base + channel * 8;
    // SAFETY: `buff_base` is 8-byte aligned (`0x0190_0400` on CV1812H or `[u64; 8]` in tests)
    // and `channel < MAILBOX_CHANNELS`.
    unsafe {
        ptr::write_volatile(addr as *mut u64, val);
    }
}

/// Sophgo CV1812H inter-core AMP mailbox driver (`Hardware` MMIO + `Simulated` QEMU/test backend).
#[derive(Debug, Clone)]
pub struct Cv1812hMailbox {
    backend: MailboxBackend,
    stats: MailboxStats,
}

impl Cv1812hMailbox {
    /// Construct a hardware-backed mailbox driver (`MAILBOX_REG_BASE`, `MAILBOX_REG_BUFF`).
    #[inline]
    pub const fn new_hardware(reg_base: usize, buff_base: usize) -> Self {
        Self {
            backend: MailboxBackend::Hardware {
                reg_base,
                buff_base,
            },
            stats: MailboxStats {
                tx_packets: 0,
                rx_packets: 0,
                sim_injected: 0,
                busy_errors: 0,
            },
        }
    }

    /// Construct an in-memory simulated 8-channel mailbox for QEMU `virt` and host tests.
    #[inline]
    pub const fn new_simulated() -> Self {
        Self {
            backend: MailboxBackend::Simulated {
                slots: [SimSlot::Free; MAILBOX_CHANNELS],
            },
            stats: MailboxStats {
                tx_packets: 0,
                rx_packets: 0,
                sim_injected: 0,
                busy_errors: 0,
            },
        }
    }

    /// Return `true` if backed by the in-struct 8-slot simulator.
    #[inline]
    pub const fn is_simulated(&self) -> bool {
        matches!(self.backend, MailboxBackend::Simulated { .. })
    }

    /// Snapshot current mailbox packet and saturation statistics.
    #[inline]
    pub const fn stats(&self) -> MailboxStats {
        self.stats
    }

    /// Initialize mailbox endpoint for `CPU_RTOS` (`C906L`).
    ///
    /// - Hardware mode: unmasks all 8 mailbox channels (`bits 0..7 = 0`) in
    ///   `cpu_mbox_int[CPU_RTOS].cpu_mbox_int_mask` without discarding early Linux packets.
    /// - Simulated mode: resets all 8 simulated slots to `Free`.
    pub fn init(&mut self) {
        match &mut self.backend {
            MailboxBackend::Hardware { reg_base, .. } => {
                let mask_addr = *reg_base + cpu_mbox_int_mask_offset(CPU_RTOS);
                let cur = read_reg32(mask_addr);
                write_reg32(mask_addr, cur & !CHANNEL_MASK_8BIT);
            }
            MailboxBackend::Simulated { slots } => {
                *slots = [SimSlot::Free; MAILBOX_CHANNELS];
            }
        }
    }

    /// Transmit an 8-byte [`CmdQuPacket`] from RTOS (`CPU_RTOS`) to Linux (`CPU_LINUX`).
    ///
    /// Returns the allocated channel index (`0..8`) or `Err(HalError::Busy)` when all 8 channels
    /// currently hold unconsumed traffic.
    pub fn send_to_linux(&mut self, pkt: CmdQuPacket) -> Result<u8, HalError> {
        match &mut self.backend {
            MailboxBackend::Hardware {
                reg_base,
                buff_base,
            } => {
                let rb = *reg_base;
                let bb = *buff_base;

                let status = read_reg32(rb + MBOX_STATUS_OFFSET) & CHANNEL_MASK_8BIT;
                let linux_en = read_reg32(rb + cpu_mbox_en_offset(CPU_LINUX)) & CHANNEL_MASK_8BIT;
                let linux_raw =
                    read_reg32(rb + cpu_mbox_int_raw_offset(CPU_LINUX)) & CHANNEL_MASK_8BIT;
                let rtos_en = read_reg32(rb + cpu_mbox_en_offset(CPU_RTOS)) & CHANNEL_MASK_8BIT;
                let rtos_raw =
                    read_reg32(rb + cpu_mbox_int_raw_offset(CPU_RTOS)) & CHANNEL_MASK_8BIT;
                let busy_mask = status | linux_en | linux_raw | rtos_en | rtos_raw;

                let mut chosen = None;
                for ch in 0..MAILBOX_CHANNELS {
                    let bit = 1u32 << ch;
                    if (busy_mask & bit) != 0 {
                        continue;
                    }
                    let existing = CmdQuPacket::from_raw_u64(read_slot64(bb, ch));
                    if existing.linux_valid == 0 && existing.rtos_valid == 0 {
                        chosen = Some(ch);
                        break;
                    }
                }

                let Some(ch) = chosen else {
                    self.stats.busy_errors = self.stats.busy_errors.saturating_add(1);
                    return Err(HalError::Busy);
                };

                let bit = 1u32 << ch;
                // Ensure C906L will not self-trigger on this channel when ringing C906B.
                write_reg32(rb + cpu_mbox_en_offset(CPU_RTOS), rtos_en & !bit);
                write_slot64(bb, ch, pkt.to_raw_u64());
                fence(Ordering::SeqCst);

                // Clear stale Linux latch on `ch`, route `ch` to CPU_LINUX, and ring `mbox_set`.
                write_reg32(rb + cpu_mbox_int_clr_offset(CPU_LINUX), bit);
                let cur_linux_en = read_reg32(rb + cpu_mbox_en_offset(CPU_LINUX));
                write_reg32(rb + cpu_mbox_en_offset(CPU_LINUX), cur_linux_en | bit);
                write_reg32(rb + MBOX_SET_OFFSET, bit);

                self.stats.tx_packets = self.stats.tx_packets.saturating_add(1);
                Ok(ch as u8)
            }
            MailboxBackend::Simulated { slots } => {
                for (ch, slot) in slots.iter_mut().enumerate() {
                    if matches!(slot, SimSlot::Free) {
                        *slot = SimSlot::ToLinux(pkt);
                        self.stats.tx_packets = self.stats.tx_packets.saturating_add(1);
                        return Ok(ch as u8);
                    }
                }
                self.stats.busy_errors = self.stats.busy_errors.saturating_add(1);
                Err(HalError::Busy)
            }
        }
    }

    /// Poll pending channels targeting `CPU_RTOS`, copying up to `out.len()` packets into `out`
    /// and clearing each consumed channel interrupt.
    pub fn poll_from_linux(&mut self, out: &mut [CmdQuPacket]) -> usize {
        if out.is_empty() {
            return 0;
        }

        let mut count = 0usize;
        match &mut self.backend {
            MailboxBackend::Hardware {
                reg_base,
                buff_base,
            } => {
                let rb = *reg_base;
                let bb = *buff_base;

                let mask = read_reg32(rb + cpu_mbox_int_mask_offset(CPU_RTOS)) & CHANNEL_MASK_8BIT;
                let masked_int =
                    read_reg32(rb + cpu_mbox_int_int_offset(CPU_RTOS)) & CHANNEL_MASK_8BIT;
                let raw_unmasked = (read_reg32(rb + cpu_mbox_int_raw_offset(CPU_RTOS)) & !mask)
                    & CHANNEL_MASK_8BIT;
                let pending = masked_int | raw_unmasked;
                if pending == 0 {
                    return 0;
                }

                for ch in 0..MAILBOX_CHANNELS {
                    if count >= out.len() {
                        break;
                    }
                    let bit = 1u32 << ch;
                    if (pending & bit) == 0 {
                        continue;
                    }

                    let pkt = CmdQuPacket::from_raw_u64(read_slot64(bb, ch));
                    // Zero slot valid flags before releasing channel enable & interrupt latch.
                    write_slot64(bb, ch, 0);
                    fence(Ordering::SeqCst);

                    let cur_en = read_reg32(rb + cpu_mbox_en_offset(CPU_RTOS));
                    write_reg32(rb + cpu_mbox_en_offset(CPU_RTOS), cur_en & !bit);
                    write_reg32(rb + cpu_mbox_int_clr_offset(CPU_RTOS), bit);

                    out[count] = pkt;
                    count += 1;
                    self.stats.rx_packets = self.stats.rx_packets.saturating_add(1);
                }
            }
            MailboxBackend::Simulated { slots } => {
                for slot in slots.iter_mut() {
                    if count >= out.len() {
                        break;
                    }
                    if let SimSlot::ToRtos(pkt) = *slot {
                        out[count] = pkt;
                        *slot = SimSlot::Free;
                        count += 1;
                        self.stats.rx_packets = self.stats.rx_packets.saturating_add(1);
                    }
                }
            }
        }

        count
    }

    /// Inject a simulated Linux -> RTOS packet into the first free simulated slot (`0..8`).
    ///
    /// Returns `Err(HalError::Busy)` when all 8 simulated channels are full, or
    /// `Err(HalError::Unsupported)` on a hardware-backed instance.
    pub fn simulate_linux_send(&mut self, pkt: CmdQuPacket) -> Result<u8, HalError> {
        match &mut self.backend {
            MailboxBackend::Simulated { slots } => {
                for (ch, slot) in slots.iter_mut().enumerate() {
                    if matches!(slot, SimSlot::Free) {
                        *slot = SimSlot::ToRtos(pkt);
                        self.stats.sim_injected = self.stats.sim_injected.saturating_add(1);
                        return Ok(ch as u8);
                    }
                }
                self.stats.busy_errors = self.stats.busy_errors.saturating_add(1);
                Err(HalError::Busy)
            }
            MailboxBackend::Hardware { .. } => Err(HalError::Unsupported),
        }
    }

    /// Consume and free a pending simulated RTOS -> Linux packet on `channel` (`0..8`).
    pub fn take_simulated_linux_rx(&mut self, channel: u8) -> Option<CmdQuPacket> {
        let ch = channel as usize;
        if ch >= MAILBOX_CHANNELS {
            return None;
        }
        match &mut self.backend {
            MailboxBackend::Simulated { slots } => match slots[ch] {
                SimSlot::ToLinux(pkt) => {
                    slots[ch] = SimSlot::Free;
                    Some(pkt)
                }
                SimSlot::Free | SimSlot::ToRtos(_) => None,
            },
            MailboxBackend::Hardware { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C, align(8))]
    struct MockMailboxMmio {
        regs: [u32; 64],
        buff: [u64; MAILBOX_CHANNELS],
    }

    impl MockMailboxMmio {
        const fn new() -> Self {
            Self {
                regs: [0; 64],
                buff: [0; MAILBOX_CHANNELS],
            }
        }

        fn reg_base(&mut self) -> usize {
            self.regs.as_mut_ptr() as usize
        }

        fn buff_base(&mut self) -> usize {
            self.buff.as_mut_ptr() as usize
        }
    }

    #[test]
    fn cmdqu_packet_abi_and_bitfield_encoding() {
        assert_eq!(core::mem::size_of::<CmdQuPacket>(), 8);
        assert_eq!(core::mem::align_of::<CmdQuPacket>(), 8);

        let rtos_pkt = CmdQuPacket::new_rtos(0x05, 0x7F, true, 0x8FE0_1234).expect("valid rtos");
        assert_eq!(rtos_pkt.ip_id, 0x05);
        assert_eq!(rtos_pkt.cmd_id(), 0x7F);
        assert!(rtos_pkt.is_blocking());
        assert_eq!(rtos_pkt.linux_valid, 0);
        assert_eq!(rtos_pkt.rtos_valid, 1);
        assert_eq!(rtos_pkt.param_ptr, 0x8FE0_1234);

        let raw = rtos_pkt.to_raw_u64();
        assert_eq!(
            raw.to_le_bytes(),
            [0x05, 0xFF, 0x00, 0x01, 0x34, 0x12, 0xE0, 0x8F]
        );
        assert_eq!(CmdQuPacket::from_raw_u64(raw), rtos_pkt);

        // Verify exact in-memory C layout matches `to_raw_u64()` on little-endian targets.
        #[cfg(target_endian = "little")]
        {
            // SAFETY: `CmdQuPacket` is `#[repr(C, align(8))]` with size 8 and no padding bytes.
            let mem_u64: u64 =
                unsafe { core::ptr::read(&rtos_pkt as *const CmdQuPacket as *const u64) };
            assert_eq!(mem_u64, raw);
        }

        let linux_pkt =
            CmdQuPacket::new_linux(0x02, 0x13, false, 0x8000_0040).expect("valid linux");
        assert_eq!(linux_pkt.cmd_id(), 0x13);
        assert!(!linux_pkt.is_blocking());
        assert_eq!(linux_pkt.linux_valid, 1);
        assert_eq!(linux_pkt.rtos_valid, 0);
        assert_eq!(CmdQuPacket::from_raw_u64(linux_pkt.to_raw_u64()), linux_pkt);
    }

    #[test]
    fn cmdqu_rejects_cmd_id_over_7_bits() {
        assert_eq!(
            CmdQuPacket::new_rtos(0, 0x80, false, 0),
            Err(HalError::InvalidChannel)
        );
        assert_eq!(
            CmdQuPacket::new_linux(1, 0xFF, true, 0),
            Err(HalError::InvalidChannel)
        );
    }

    #[test]
    fn simulated_mailbox_saturation_and_bidirectional_flow() {
        let mut mbox = Cv1812hMailbox::new_simulated();
        mbox.init();
        assert!(mbox.is_simulated());

        for i in 0..(MAILBOX_CHANNELS as u8) {
            let pkt = CmdQuPacket::new_rtos(1, i, false, u32::from(i) * 16).expect("pkt");
            assert_eq!(mbox.send_to_linux(pkt), Ok(i));
        }

        // 9th send while all 8 channels are pending must fail with HalError::Busy.
        let overflow = CmdQuPacket::new_rtos(1, 9, true, 0xDEAD_BEEF).expect("overflow pkt");
        assert_eq!(mbox.send_to_linux(overflow), Err(HalError::Busy));
        assert_eq!(mbox.simulate_linux_send(overflow), Err(HalError::Busy));
        assert_eq!(mbox.stats().tx_packets, 8);
        assert_eq!(mbox.stats().busy_errors, 2);

        // Linux consumes channel 3 and channel 6, freeing 2 slots.
        let rx3 = mbox.take_simulated_linux_rx(3).expect("ch3 pending");
        assert_eq!(rx3.cmd_id(), 3);
        assert_eq!(mbox.take_simulated_linux_rx(3), None);
        let rx6 = mbox.take_simulated_linux_rx(6).expect("ch6 pending");
        assert_eq!(rx6.cmd_id(), 6);

        // Inject 2 Linux -> RTOS packets into the freed slots (channels 3 and 6).
        let in_a = CmdQuPacket::new_linux(4, 0x21, true, 0x8FE0_0100).expect("in_a");
        let in_b = CmdQuPacket::new_linux(4, 0x22, false, 0x8FE0_0200).expect("in_b");
        assert_eq!(mbox.simulate_linux_send(in_a), Ok(3));
        assert_eq!(mbox.simulate_linux_send(in_b), Ok(6));
        assert_eq!(mbox.stats().sim_injected, 2);

        // Partial poll (1-element buffer) must preserve the second packet without dropping it.
        let mut one = [CmdQuPacket::default(); 1];
        assert_eq!(mbox.poll_from_linux(&mut one), 1);
        assert_eq!(one[0], in_a);

        let mut rest = [CmdQuPacket::default(); 4];
        assert_eq!(mbox.poll_from_linux(&mut rest), 1);
        assert_eq!(rest[0], in_b);
        assert_eq!(mbox.stats().rx_packets, 2);
    }

    #[test]
    fn hardware_mailbox_register_doorbell_and_poll_protocol() {
        let mut mock = MockMailboxMmio::new();
        // Start with all 8 channels masked for CPU_RTOS (reset state 0xFF).
        mock.regs[cpu_mbox_int_mask_offset(CPU_RTOS) / 4] = 0xFF;

        let mut mbox = Cv1812hMailbox::new_hardware(mock.reg_base(), mock.buff_base());
        assert!(!mbox.is_simulated());
        mbox.init();
        assert_eq!(
            mock.regs[cpu_mbox_int_mask_offset(CPU_RTOS) / 4] & 0xFF,
            0x00
        );

        // RTOS -> Linux send allocates channel 0 and rings CPU_LINUX doorbell.
        let tx = CmdQuPacket::new_rtos(0x0A, 0x33, true, 0x8FE1_0000).expect("tx");
        assert_eq!(mbox.send_to_linux(tx), Ok(0));
        assert_eq!(CmdQuPacket::from_raw_u64(mock.buff[0]), tx);
        assert_eq!(mock.regs[cpu_mbox_en_offset(CPU_LINUX) / 4] & 1, 1);
        assert_eq!(mock.regs[MBOX_SET_OFFSET / 4], 1);

        // Simulate Linux queuing a message on channel 2 targeting CPU_RTOS.
        let rx_expected = CmdQuPacket::new_linux(0x0B, 0x44, false, 0x8FE2_0000).expect("rx");
        mock.buff[2] = rx_expected.to_raw_u64();
        mock.regs[cpu_mbox_en_offset(CPU_RTOS) / 4] |= 1 << 2;
        mock.regs[cpu_mbox_int_int_offset(CPU_RTOS) / 4] |= 1 << 2;

        let mut out = [CmdQuPacket::default(); 4];
        assert_eq!(mbox.poll_from_linux(&mut out), 1);
        assert_eq!(out[0], rx_expected);
        assert_eq!(mock.buff[2], 0);
        assert_eq!(mock.regs[cpu_mbox_en_offset(CPU_RTOS) / 4] & (1 << 2), 0);
        assert_eq!(mock.regs[cpu_mbox_int_clr_offset(CPU_RTOS) / 4], 1 << 2);
    }
}
