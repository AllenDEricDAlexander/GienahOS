//! QEMU-only Ethernet/TCP transport for lx60-nommu. The QEMU OpenCores
//! controller has 32-bit descriptor registers and 16 KiB of DMA RAM.
//! See QEMU hw/net/opencores_eth.c and hw/xtensa/xtfpga.c.

use core::{
    mem::{size_of, MaybeUninit},
    ptr::{addr_of_mut, read_volatile, write_bytes, write_volatile},
    slice,
    sync::atomic::{compiler_fence, Ordering},
};
use gienah_hal::{
    parse_ipv4, HalError, NetStack, PlugState, SocketId, WifiApInfo, WifiStationStatus,
    MAX_NET_SOCKETS,
};
use gienah_kernel::{tick_count, Timeout};
use gienah_os::{cell::SyncCell, device};
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet, SocketStorage},
    phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken},
    socket::tcp::{Socket, SocketBuffer, State},
    time::{Duration, Instant},
    wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Address},
};

const REGS: usize = 0x9d03_0000;
const DESCS: usize = 0x9d03_0400;
const PACKET_RAM: usize = 0x9d80_0000;
const MODER: usize = 0x00;
const INT_SOURCE: usize = 0x04;
const INT_MASK: usize = 0x08;
const PACKETLEN: usize = 0x18;
const TX_BD_NUM: usize = 0x20;
const MIICOMMAND: usize = 0x2c;
const MIIADDRESS: usize = 0x30;
const MIIRX_DATA: usize = 0x38;
const MAC_ADDR0: usize = 0x40;
const MAC_ADDR1: usize = 0x44;
const RX_ENABLE: u32 = 0x1;
const TX_ENABLE: u32 = 0x2;
const RESET: u32 = 0x800;
const PAD: u32 = 0x8000;
const BD_OWNED: u32 = 0x8000;
const BD_WRAP: u32 = 0x2000;
const BD_TX_PAD: u32 = 0x1000;
const BD_RX_ERRORS: u32 = 0x00ff;
const PACKET_SIZE: usize = 2048;
const ETHERNET_MTU: usize = 1514; // Ethernet header included, FCS excluded.
const RX_FIRST: usize = 1;
const RX_LAST: usize = 7;
const RX_BUDGET: u8 = 16;
const TX_BUDGET: u8 = 16;
const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const IP: [u8; 4] = [10, 0, 2, 15];
const GATEWAY: Ipv4Address = Ipv4Address::new(10, 0, 2, 2);

// This QEMU profile exclusively owns the controller. Volatile descriptor
// accesses and ownership fences separate CPU and emulated DMA accesses.
fn read_reg(offset: usize) -> u32 {
    unsafe { read_volatile((REGS + offset) as *const u32) }
}

fn write_reg(offset: usize, value: u32) {
    unsafe { write_volatile((REGS + offset) as *mut u32, value) }
}

fn read_flags(slot: usize) -> u32 {
    unsafe { read_volatile((DESCS + 8 * slot) as *const u32) }
}

fn write_flags(slot: usize, flags: u32) {
    unsafe { write_volatile((DESCS + 8 * slot) as *mut u32, flags) }
}

fn packet_address(slot: usize) -> usize {
    PACKET_RAM + PACKET_SIZE * slot
}

fn assign_buffer(slot: usize) {
    unsafe {
        write_volatile(
            (DESCS + 8 * slot + 4) as *mut u32,
            packet_address(slot) as u32,
        )
    }
}

fn ownership_fence() {
    compiler_fence(Ordering::SeqCst);
    #[cfg(target_arch = "xtensa")]
    unsafe {
        core::arch::asm!("memw", options(nostack));
    }
    compiler_fence(Ordering::SeqCst);
}

fn release_rx(slot: usize) {
    ownership_fence();
    write_flags(slot, BD_OWNED | if slot == RX_LAST { BD_WRAP } else { 0 });
}

struct OpenEthDevice {
    rx_slot: usize,
    rx_budget: u8,
    tx_budget: u8,
}

impl OpenEthDevice {
    fn new() -> Self {
        write_reg(MODER, RESET);
        write_reg(MODER, 0);
        write_reg(INT_MASK, 0); // Polling without a network ISR.
        write_reg(INT_SOURCE, u32::MAX);
        write_reg(TX_BD_NUM, RX_FIRST as u32);
        // QEMU appends/pads receive FCS. Accept the full non-jumbo frame.
        write_reg(PACKETLEN, (64 << 16) | 1518);
        write_reg(
            MAC_ADDR0,
            u32::from_be_bytes([MAC[2], MAC[3], MAC[4], MAC[5]]),
        );
        write_reg(MAC_ADDR1, u16::from_be_bytes([MAC[0], MAC[1]]) as u32);
        assign_buffer(0);
        write_flags(0, BD_WRAP);
        for slot in RX_FIRST..=RX_LAST {
            assign_buffer(slot);
            release_rx(slot);
        }
        write_reg(MODER, PAD | RX_ENABLE | TX_ENABLE);
        Self {
            rx_slot: RX_FIRST,
            rx_budget: 0,
            tx_budget: 0,
        }
    }

    fn link_up(&self) -> bool {
        // PHY 1, Basic Status Register 1, read-status command.
        write_reg(MIIADDRESS, (1 << 8) | 1);
        write_reg(MIICOMMAND, 2);
        read_reg(MIIRX_DATA) & 0x4 != 0
    }

    fn begin_poll(&mut self) {
        self.rx_budget = RX_BUDGET;
        self.tx_budget = TX_BUDGET;
        write_reg(INT_SOURCE, u32::MAX);
    }

    fn tx_available(&self) -> bool {
        self.tx_budget != 0 && read_flags(0) & BD_OWNED == 0
    }

    fn next_rx(slot: usize) -> usize {
        if slot == RX_LAST {
            RX_FIRST
        } else {
            slot + 1
        }
    }
}

struct PacketRx<'a> {
    slot: usize,
    len: usize,
    cursor: &'a mut usize,
}

impl Drop for PacketRx<'_> {
    fn drop(&mut self) {
        release_rx(self.slot);
        *self.cursor = OpenEthDevice::next_rx(self.slot);
    }
}

impl RxToken for PacketRx<'_> {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        ownership_fence();
        // Emulated DMA released this descriptor, the slot cannot be reused
        // before Drop, and length was checked against the Ethernet MTU.
        let bytes =
            unsafe { slice::from_raw_parts_mut(packet_address(self.slot) as *mut u8, self.len) };
        f(bytes)
    }
}

struct PacketTx<'a> {
    budget: &'a mut u8,
}

impl TxToken for PacketTx<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        // smoltcp respects the advertised MTU. This token exclusively owns
        // the free transmit descriptor until publishing its ready bit.
        assert!(len <= ETHERNET_MTU);
        ownership_fence();
        let bytes = unsafe { slice::from_raw_parts_mut(PACKET_RAM as *mut u8, len) };
        let result = f(bytes);
        *self.budget -= 1;
        ownership_fence();
        write_flags(0, ((len as u32) << 16) | BD_OWNED | BD_WRAP | BD_TX_PAD);
        result
    }
}

impl Device for OpenEthDevice {
    type RxToken<'a> = PacketRx<'a>;
    type TxToken<'a> = PacketTx<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        while self.rx_budget != 0 && self.tx_available() {
            let slot = self.rx_slot;
            let flags = read_flags(slot);
            if flags & BD_OWNED != 0 {
                return None;
            }
            self.rx_budget -= 1;
            let wire_len = (flags >> 16) as usize;
            if flags & BD_RX_ERRORS != 0 || !(18..=ETHERNET_MTU + 4).contains(&wire_len) {
                release_rx(slot);
                self.rx_slot = Self::next_rx(slot);
                continue;
            }
            return Some((
                PacketRx {
                    slot,
                    len: wire_len - 4,
                    cursor: &mut self.rx_slot,
                },
                PacketTx {
                    budget: &mut self.tx_budget,
                },
            ));
        }
        None
    }

    fn transmit(&mut self, _: Instant) -> Option<Self::TxToken<'_>> {
        self.tx_available().then_some(PacketTx {
            budget: &mut self.tx_budget,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = ETHERNET_MTU;
        caps.max_burst_size = Some(7);
        caps
    }
}

// The HTTP task processes one connection. A second inbound slot can listen
// while the previous response completes its graceful close. The remaining
// two slots serve MQTT and OTA.
const INBOUND_SLOTS: usize = 2;
const RX_BYTES: usize = 4096;
const TX_BYTES: usize = 8192;
const CLOSE_TIMEOUT_MS: u32 = 6000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Free,
    Listening,
    Inbound,
    Outbound,
    Closing(u32),
}

struct OpenEthNet {
    iface: Interface,
    eth: OpenEthDevice,
    sockets: SocketSet<'static>,
    handles: [SocketHandle; MAX_NET_SOCKETS],
    slots: [Slot; MAX_NET_SOCKETS],
    listen_port: Option<u16>,
    next_ephemeral: u16,
    link_up: bool,
    last_tick: u32,
    elapsed_ms: i64,
}

impl OpenEthNet {
    fn new(sockets: SocketSet<'static>, handles: [SocketHandle; MAX_NET_SOCKETS]) -> Self {
        let mut eth = OpenEthDevice::new();
        let mut config = Config::new(HardwareAddress::Ethernet(EthernetAddress(MAC)));
        config.random_seed = u64::from(tick_count()) ^ 0x5254_0012_3456;
        let mut iface = Interface::new(config, &mut eth, Instant::from_millis(0));
        iface.update_ip_addrs(|addresses| {
            addresses
                .push(IpCidr::new(IpAddress::Ipv4(Ipv4Address(IP)), 24))
                .expect("QEMU interface IP capacity");
        });
        iface
            .routes_mut()
            .add_default_ipv4_route(GATEWAY)
            .expect("QEMU interface route capacity");
        let link_up = eth.link_up();
        Self {
            iface,
            eth,
            sockets,
            handles,
            slots: [Slot::Free; MAX_NET_SOCKETS],
            listen_port: None,
            next_ephemeral: 49152,
            link_up,
            last_tick: tick_count(),
            elapsed_ms: 0,
        }
    }

    fn socket(&self, index: usize) -> &Socket<'static> {
        self.sockets.get::<Socket>(self.handles[index])
    }

    fn socket_mut(&mut self, index: usize) -> &mut Socket<'static> {
        self.sockets.get_mut::<Socket>(self.handles[index])
    }

    fn active_index(&self, sock: SocketId) -> Result<usize, HalError> {
        let index = usize::from(sock);
        match self.slots.get(index) {
            Some(Slot::Inbound | Slot::Outbound) => Ok(index),
            Some(_) => Err(HalError::NotAttached),
            None => Err(HalError::InvalidChannel),
        }
    }

    fn maintain_listener(&mut self) -> Result<(), HalError> {
        let Some(port) = self.listen_port.filter(|_| self.link_up) else {
            return Ok(());
        };
        for index in 0..INBOUND_SLOTS {
            if self.slots[index] == Slot::Listening {
                if !self.socket(index).is_open() {
                    // The remote abandoned the connection before accept.
                    self.slots[index] = Slot::Free;
                } else {
                    return Ok(());
                }
            }
        }
        if let Some(index) = (0..INBOUND_SLOTS).find(|&i| self.slots[i] == Slot::Free) {
            let sock = self.socket_mut(index);
            sock.listen(port).map_err(|_| HalError::ProtocolError)?;
            sock.set_timeout(Some(Duration::from_secs(20)));
            self.slots[index] = Slot::Listening;
        }
        // Two closing slots can temporarily delay accepting another SYN.
        // Keep the logical port bound and retry on the next poll.
        Ok(())
    }

    fn reap_closing(&mut self, now: u32) {
        for index in 0..MAX_NET_SOCKETS {
            if let Slot::Closing(start) = self.slots[index] {
                if !self.socket(index).is_open() {
                    self.slots[index] = Slot::Free;
                } else if now.wrapping_sub(start) >= CLOSE_TIMEOUT_MS {
                    // Let the next poll dispatch the final RST before
                    // reusing a slot whose remote stopped responding.
                    self.socket_mut(index).abort();
                }
            }
        }
    }

    fn allocate_ephemeral(&mut self) -> u16 {
        let port = self.next_ephemeral;
        self.next_ephemeral = if port == u16::MAX { 49152 } else { port + 1 };
        port
    }
}

impl NetStack for OpenEthNet {
    fn driver_name(&self) -> &'static str {
        "qemu-openeth(smoltcp)"
    }

    fn probe(&mut self) -> bool {
        read_reg(MODER) & (RX_ENABLE | TX_ENABLE) == (RX_ENABLE | TX_ENABLE)
            && read_reg(MAC_ADDR1) == u16::from_be_bytes([MAC[0], MAC[1]]) as u32
    }

    fn poll(&mut self) -> Result<(), HalError> {
        let now = tick_count();
        self.elapsed_ms += i64::from(now.wrapping_sub(self.last_tick));
        self.last_tick = now;
        let link_up = self.eth.link_up();
        if self.link_up && !link_up {
            for index in 0..MAX_NET_SOCKETS {
                self.socket_mut(index).abort();
            }
        }
        self.link_up = link_up;
        self.eth.begin_poll();
        self.iface.poll(
            Instant::from_millis(self.elapsed_ms),
            &mut self.eth,
            &mut self.sockets,
        );
        self.reap_closing(now);
        self.maintain_listener()
    }

    fn station_status(&self) -> WifiStationStatus {
        if !self.link_up {
            return WifiStationStatus::disconnected();
        }
        let label = b"QEMU Ethernet";
        let mut status = WifiStationStatus::disconnected();
        status.connected = true;
        status.ip = IP;
        status.ssid[..label.len()].copy_from_slice(label);
        status.ssid_len = label.len() as u8;
        // Ethernet cannot supply RF metrics or an actual Wi-Fi SSID.
        status.rssi = i8::MIN;
        status
    }

    fn connect_ap(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
        Err(HalError::Unsupported)
    }

    fn start_config_portal(&mut self, _: &str, _: &str) -> Result<[u8; 4], HalError> {
        Err(HalError::Unsupported)
    }

    fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
        // This Ethernet controller stores no radio credentials.
        Ok(())
    }

    fn scan_networks(&mut self, _: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
        Ok((0, 0))
    }

    fn tcp_listen(&mut self, port: u16) -> Result<(), HalError> {
        if port == 0 {
            return Err(HalError::InvalidChannel);
        }
        if !self.link_up {
            return Err(HalError::NotAttached);
        }
        if self.listen_port != Some(port) {
            for index in 0..INBOUND_SLOTS {
                if self.slots[index] == Slot::Listening {
                    self.socket_mut(index).abort();
                    self.slots[index] = Slot::Free;
                }
            }
            self.listen_port = Some(port);
        }
        self.maintain_listener()
    }

    fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
        if !self.link_up {
            return Err(HalError::NotAttached);
        }
        self.maintain_listener()?;
        if self.slots.contains(&Slot::Inbound) {
            return Ok(None);
        }
        for index in 0..INBOUND_SLOTS {
            if self.slots[index] == Slot::Listening && self.socket(index).may_send() {
                self.slots[index] = Slot::Inbound;
                self.maintain_listener()?;
                return Ok(Some(index as SocketId));
            }
        }
        Ok(None)
    }

    fn tcp_connect(&mut self, host: &str, port: u16) -> Result<SocketId, HalError> {
        let ip = parse_ipv4(host).ok_or(HalError::InvalidChannel)?;
        if port == 0 || ip == [0; 4] {
            return Err(HalError::InvalidChannel);
        }
        if !self.link_up {
            return Err(HalError::NotAttached);
        }
        let index = (INBOUND_SLOTS..MAX_NET_SOCKETS)
            .find(|&i| self.slots[i] == Slot::Free)
            .ok_or(HalError::Busy)?;
        let local_port = self.allocate_ephemeral();
        let handle = self.handles[index];
        let sock = self.sockets.get_mut::<Socket>(handle);
        sock.connect(
            self.iface.context(),
            (IpAddress::Ipv4(Ipv4Address(ip)), port),
            local_port,
        )
        .map_err(|_| HalError::ProtocolError)?;
        sock.set_timeout(Some(Duration::from_secs(90)));
        self.slots[index] = Slot::Outbound;
        Ok(index as SocketId)
    }

    fn tcp_is_connected(&mut self, sock: SocketId) -> bool {
        let Ok(index) = self.active_index(sock) else {
            return false;
        };
        let tcp = self.socket(index);
        self.link_up
            && tcp.may_send()
            && (self.slots[index] == Slot::Inbound
                || tcp.state() != State::CloseWait
                || tcp.can_recv())
    }

    fn tcp_connection_status(&mut self, sock: SocketId) -> Result<bool, HalError> {
        let index = self.active_index(sock)?;
        if !self.link_up {
            return Err(HalError::NotAttached);
        }
        if self.tcp_is_connected(sock) {
            return Ok(true);
        }
        match self.socket(index).state() {
            State::SynSent | State::SynReceived => Ok(false),
            _ => Err(HalError::NotAttached),
        }
    }

    fn tcp_send(&mut self, sock: SocketId, data: &[u8]) -> Result<usize, HalError> {
        if data.is_empty() {
            return Ok(0);
        }
        let index = self.active_index(sock)?;
        if !self.link_up
            || (self.slots[index] == Slot::Outbound
                && self.socket(index).state() == State::CloseWait)
        {
            return Err(HalError::NotAttached);
        }
        let tcp = self.socket_mut(index);
        if !tcp.may_send() {
            return Err(if tcp.is_active() {
                HalError::Busy
            } else {
                HalError::NotAttached
            });
        }
        let copied = tcp.send_slice(data).map_err(|_| HalError::NotAttached)?;
        if copied == 0 {
            Err(HalError::Busy)
        } else {
            Ok(copied)
        }
    }

    fn tcp_recv(&mut self, sock: SocketId, buf: &mut [u8]) -> Result<usize, HalError> {
        if buf.is_empty() {
            return Ok(0);
        }
        let index = self.active_index(sock)?;
        if !self.link_up {
            return Err(HalError::NotAttached);
        }
        let tcp = self.socket_mut(index);
        if !tcp.can_recv() {
            return if tcp.is_active() {
                Ok(0)
            } else {
                Err(HalError::NotAttached)
            };
        }
        tcp.recv_slice(buf).map_err(|_| HalError::ProtocolError)
    }

    fn tcp_close(&mut self, sock: SocketId) -> Result<(), HalError> {
        let index = usize::from(sock);
        match self.slots.get(index) {
            Some(Slot::Inbound | Slot::Outbound) => {
                self.socket_mut(index).close();
                self.slots[index] = Slot::Closing(tick_count());
            }
            Some(_) => return Ok(()),
            None => return Err(HalError::InvalidChannel),
        }
        self.maintain_listener()
    }

    fn tcp_abort(&mut self, sock: SocketId) -> Result<(), HalError> {
        let index = usize::from(sock);
        match self.slots.get(index) {
            Some(Slot::Inbound | Slot::Outbound) => {
                self.socket_mut(index).abort();
                // Allow the next network poll to send the RST before reuse.
                self.slots[index] = Slot::Closing(tick_count());
            }
            Some(_) => return Ok(()),
            None => return Err(HalError::InvalidChannel),
        }
        Ok(())
    }
}

#[repr(C)]
struct SocketMemory {
    rx: [u8; RX_BYTES],
    tx: [u8; TX_BYTES],
}

#[repr(C)]
struct NetArena {
    net: MaybeUninit<OpenEthNet>,
    storage: [SocketStorage<'static>; MAX_NET_SOCKETS],
    buffers: [SocketMemory; MAX_NET_SOCKETS],
}

const _: () = assert!(size_of::<NetArena>() <= 128 * 1024);

// The QEMU-only NOLOAD section resides in sysram, outside the simulated
// ESP8266 DRAM. Initialize the required fields and byte buffers in place.
#[link_section = ".qemu_net"]
static mut ARENA: MaybeUninit<NetArena> = MaybeUninit::uninit();
static REGISTERED: SyncCell<bool> = SyncCell::new(false);

pub fn register() -> Result<(), HalError> {
    if device::find("net0").is_some() {
        return Err(HalError::Busy);
    }
    let reserved = REGISTERED
        .try_with(|used| {
            let first = !*used;
            *used = true;
            first
        })
        .unwrap_or(false);
    if !reserved {
        return Err(HalError::Busy);
    }
    // REGISTERED grants exclusive access once per guest boot. The socket
    // table, byte buffers for each socket, and network object are disjoint.
    // Initialize storage before creating the references. The OS device
    // registry becomes the sole owner of the network object.
    let net = unsafe {
        let arena = addr_of_mut!(ARENA).cast::<NetArena>();
        let storage = addr_of_mut!((*arena).storage);
        storage.write(core::array::from_fn(|_| SocketStorage::EMPTY));
        let buffers = addr_of_mut!((*arena).buffers);
        write_bytes(buffers, 0, 1);
        let mut sockets = SocketSet::new(&mut (*storage)[..]);
        let handles = core::array::from_fn(|index| {
            let b = &mut *buffers.cast::<SocketMemory>().add(index);
            sockets.add(Socket::new(
                SocketBuffer::new(&mut b.rx[..]),
                SocketBuffer::new(&mut b.tx[..]),
            ))
        });
        let place = addr_of_mut!((*arena).net).cast::<OpenEthNet>();
        place.write(OpenEthNet::new(sockets, handles));
        &mut *place
    };
    let handle = device::register_net_named("net0", net)?;
    if device::probe(handle, Timeout::from_ms(100))? != PlugState::Online {
        return Err(HalError::NotAttached);
    }
    Ok(())
}
