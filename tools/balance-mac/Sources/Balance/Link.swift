import Combine
import CoreBluetooth
import Darwin
import Foundation
import IOBluetooth

struct BalanceEndpoint: Identifiable, Hashable {
    fileprivate enum Transport: Hashable {
        case classic(address: String)
        case serial(path: String)
    }

    let id: String
    let name: String
    let detail: String
    fileprivate let transport: Transport

    private var isKnownModule: Bool {
        let label = name.uppercased().replacingOccurrences(of: "-", with: "")
        return label.contains("HC06") || label.contains("BT04A")
    }

    var isNativeModule: Bool {
        if case .classic = transport { return isKnownModule }
        return false
    }

    var displayRank: Int {
        if isNativeModule { return 0 }
        if isKnownModule { return 1 }
        if case .classic = transport { return 2 }
        return 3
    }

    static func classic(name: String, address: String, knownSPP: Bool) -> Self {
        Self(id: "classic:" + address, name: name,
             detail: knownSPP ? "经典蓝牙 SPP · \(address)" : "已配对蓝牙 · \(address)",
             transport: .classic(address: address))
    }

    static func serial(path: String) -> Self {
        let basename = (path as NSString).lastPathComponent
        let name = basename.hasPrefix("cu.") ? String(basename.dropFirst(3)) : basename
        return Self(id: "serial:" + path, name: name,
                    detail: "串行端口 · \(path)", transport: .serial(path: path))
    }
}

/// The application only opens the device explicitly selected by the operator.
/// All receive and state notifications are delivered on the main actor.
@MainActor
final class BalanceLink: ObservableObject {
    enum Status: Equatable {
        case disconnected
        case connecting
        case connected
        case failed(String)

        var isConnected: Bool { self == .connected }
    }

    @Published private(set) var endpoints: [BalanceEndpoint] = []
    @Published private(set) var status: Status = .disconnected
    var onBytes: ((Data) -> Void)?

    private var generation = UUID()
    private var pairedDevices: [String: IOBluetoothDevice] = [:]
    private var channel: IOBluetoothRFCOMMChannel?
    private var delegate: RFCOMMCallbacks?
    private var querying = false
    // SDP has no cancellation API. Keep any abandoned query's callback object
    // alive until the SDK completes the query, even after a new connection starts.
    private var retiredQueries: [UUID: RFCOMMCallbacks] = [:]
    private var connectTimeout: Task<Void, Never>?
    private var writeTimeout: Task<Void, Never>?
    private struct PendingWrite {
        let storage: NSData
        let reference: UInt
    }
    private var pendingWrite: PendingWrite?
    private var writeReference: UInt = 0
    private var pendingSafety: Data?

    private var serialFD: Int32 = -1
    private var serialSource: DispatchSourceRead?
    private var serialOpenWork: DispatchWorkItem?
    private var serialClosing = false
    private var deferredSerialOpen: (path: String, generation: UUID)?
    private var serialStallStarted: TimeInterval?

    private static let sppUUID = IOBluetoothSDPUUID(uuid16: 0x1101)!
    private static let writeDeadline: UInt64 = 150_000_000
    private static let serialOpenQueue = DispatchQueue(label: "GienahBalance.serial-open")

    // Supplied endpoints can be used for an isolated software loopback test.
    // The normal application starts with an empty device list.
    init(endpoints: [BalanceEndpoint] = []) {
        self.endpoints = endpoints
    }

    func refreshEndpoints() {
        var candidates: [BalanceEndpoint] = []
        var devices: [String: IOBluetoothDevice] = [:]
        let authorization = CBManager.authorization
        let denied = authorization == .denied || authorization == .restricted
        if !denied {
            for device in IOBluetoothDevice.pairedDevices() as? [IOBluetoothDevice] ?? [] {
                guard let address = device.addressString, !address.isEmpty else { continue }
                let deviceName = device.name ?? ""
                let name = deviceName.isEmpty ? address : deviceName
                let knownSPP = device.getServiceRecord(for: Self.sppUUID) != nil
                devices[address] = device
                candidates.append(.classic(name: name, address: address, knownSPP: knownSPP))
            }
        }
        // Serial fallback supports an OS-created outgoing SPP port or USB-to-TTL.
        // The system's incoming listener and internal debug ports are omitted.
        let names = (try? FileManager.default.contentsOfDirectory(atPath: "/dev")) ?? []
        for name in names where name.hasPrefix("cu.") {
            let normalized = name.lowercased()
            guard !normalized.contains("incoming-port"), !normalized.contains("debug") else {
                continue
            }
            candidates.append(.serial(path: "/dev/" + name))
        }
        pairedDevices = devices
        endpoints = candidates.sorted { lhs, rhs in
            if lhs.displayRank != rhs.displayRank { return lhs.displayRank < rhs.displayRank }
            return lhs.name.localizedStandardCompare(rhs.name) == .orderedAscending
        }
        if !status.isConnected, status != .connecting {
            if denied {
                status = .failed("蓝牙权限未开启。请在系统设置 → 隐私与安全性 → 蓝牙中允许本应用。")
            } else if case .failed = status {
                status = .disconnected
            }
        }
    }

    func connect(_ endpoint: BalanceEndpoint) {
        disconnect()
        guard endpoints.contains(endpoint) else {
            status = .failed("设备列表已更新，请重新刷新和选择设备。")
            return
        }
        status = .connecting
        let session = generation
        switch endpoint.transport {
        case .classic(let address):
            guard let device = pairedDevices[address], device.isPaired() else {
                fail("请先在系统蓝牙设置中配对该模块，再刷新设备。")
                return
            }
            let callbacks = RFCOMMCallbacks(owner: self, generation: session)
            delegate = callbacks
            // Some BT04-A modules accept RFCOMM immediately but time out
            // on a fresh SDP query. Use the paired device's own SPP record.
            if let channelID = sppChannelID(device) {
                openChannel(device, channelID: channelID, callbacks: callbacks)
            } else {
                // Bound retention of callbacks from abandoned SDP queries.
                guard retiredQueries.count < 8 else {
                    fail("系统蓝牙服务查询繁忙，请稍后重试。")
                    return
                }
                querying = true
                let result = device.performSDPQuery(callbacks)
                if result != kIOReturnSuccess {
                    querying = false
                    fail("无法查询蓝牙串口服务（\(hex(result))）。请确认模块已配对且通电。")
                    return
                }
            }
        case .serial(let path):
            if serialClosing {
                deferredSerialOpen = (path, session)
            } else {
                beginSerialOpen(path: path, generation: session)
            }
        }
        guard generation == session, status == .connecting else { return }
        connectTimeout = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 20_000_000_000)
            guard !Task.isCancelled, let self, self.generation == session,
                  self.status == .connecting else { return }
            self.fail("连接超时。请确认小车蓝牙模块已通电、已配对且未被其它应用占用。")
        }
    }

    func disconnect() {
        generation = UUID()
        connectTimeout?.cancel()
        connectTimeout = nil
        writeTimeout?.cancel()
        writeTimeout = nil
        pendingSafety = nil
        if querying, let delegate {
            retiredQueries[delegate.generation] = delegate
        }
        querying = false
        if let channel {
            _ = channel.setDelegate(nil)
            _ = channel.close()
        }
        channel = nil
        delegate = nil
        // The channel is closed while any outstanding async-write storage is
        // still alive. Release it only after close.
        pendingWrite = nil

        serialOpenWork?.cancel()
        serialOpenWork = nil
        deferredSerialOpen = nil
        if serialFD >= 0 { _ = tcflush(serialFD, TCOFLUSH) }
        if let serialSource {
            serialClosing = true
            serialSource.cancel()
        }
        serialSource = nil
        serialFD = -1
        serialStallStarted = nil
        status = .disconnected
    }

    /// Returns whether the complete frame was submitted for transmission.
    /// Movement and configuration commands are never queued by this layer.
    /// A single emergency-stop/disarm frame may wait for an active RFCOMM write.
    @discardableResult
    func send(_ frame: Data) -> Bool {
        guard status.isConnected, frame.count == BalanceWire.commandLength else { return false }
        let bytes = [UInt8](frame)
        guard bytes.starts(with: BalanceWire.header),
              let kind = BalanceCommand(rawValue: bytes[3]),
              BalanceWire.crc16(bytes.prefix(18)) == (UInt16(bytes[18]) | UInt16(bytes[19]) << 8)
        else { return false }

        if let channel {
            return sendBluetooth(frame, kind: kind, channel: channel)
        }
        guard serialFD >= 0 else { return false }
        return sendSerial(frame, kind: kind)
    }

    private func fail(_ message: String) {
        disconnect()
        status = .failed(message)
    }

    private func connected() {
        connectTimeout?.cancel()
        connectTimeout = nil
        status = .connected
    }

    private func hex(_ result: IOReturn) -> String {
        String(format: "0x%08X", UInt32(bitPattern: result))
    }

    fileprivate func queried(_ sender: RFCOMMCallbacks, device: IOBluetoothDevice, result: IOReturn) {
        retiredQueries.removeValue(forKey: sender.generation)
        guard sender.generation == generation, querying, status == .connecting else { return }
        querying = false
        guard result == kIOReturnSuccess else {
            fail("蓝牙服务查询失败（\(hex(result))）。请确认模块在连接范围内。")
            return
        }
        guard let channelID = sppChannelID(device) else {
            fail("该设备未提供经典蓝牙 SPP 串口服务。请确认是 HC-06/BT04-A 串口模块。")
            return
        }
        openChannel(device, channelID: channelID, callbacks: sender)
    }

    private func sppChannelID(_ device: IOBluetoothDevice) -> BluetoothRFCOMMChannelID? {
        var channelID: BluetoothRFCOMMChannelID = 0
        guard let service = device.getServiceRecord(for: Self.sppUUID),
              service.getRFCOMMChannelID(&channelID) == kIOReturnSuccess,
              (1...30).contains(channelID) else { return nil }
        return channelID
    }

    private func openChannel(_ device: IOBluetoothDevice, channelID: BluetoothRFCOMMChannelID,
                             callbacks: RFCOMMCallbacks) {
        var opened: IOBluetoothRFCOMMChannel?
        let status = device.openRFCOMMChannelAsync(&opened, withChannelID: channelID, delegate: callbacks)
        guard status == kIOReturnSuccess, let opened else {
            fail("无法打开蓝牙串口（\(hex(status))）。请确认没有其它应用占用。")
            return
        }
        channel = opened
    }

    fileprivate func opened(_ sender: RFCOMMCallbacks, channel callbackChannel: IOBluetoothRFCOMMChannel,
                            result: IOReturn) {
        guard sender.generation == generation, callbackChannel === channel, status == .connecting else {
            return
        }
        guard result == kIOReturnSuccess, callbackChannel.isOpen(),
              callbackChannel.getMTU() >= BalanceWire.commandLength else {
            fail("蓝牙串口打开失败（\(hex(result))）。")
            return
        }
        // SPP is a transparent byte stream. The module's physical UART is
        // configured independently at 9600 8N1; do not send AT commands.
        connected()
    }

    fileprivate func closed(_ sender: RFCOMMCallbacks, channel callbackChannel: IOBluetoothRFCOMMChannel) {
        guard sender.generation == generation, callbackChannel === channel else { return }
        fail("蓝牙连接已断开。")
    }

    fileprivate func received(_ sender: RFCOMMCallbacks, channel callbackChannel: IOBluetoothRFCOMMChannel,
                              data: Data) {
        guard sender.generation == generation, callbackChannel === channel, status.isConnected else { return }
        onBytes?(data)
    }

    fileprivate func wrote(_ sender: RFCOMMCallbacks, channel callbackChannel: IOBluetoothRFCOMMChannel,
                           reference: UInt, result: IOReturn, bytesWritten: Int? = nil) {
        guard sender.generation == generation, callbackChannel === channel,
              let pending = pendingWrite, pending.reference == reference,
              status.isConnected else { return }
        writeTimeout?.cancel()
        writeTimeout = nil
        pendingWrite = nil
        guard result == kIOReturnSuccess, bytesWritten == nil || bytesWritten == pending.storage.length else {
            fail("蓝牙发送未完成（\(hex(result))）。")
            return
        }
        if let safety = pendingSafety {
            pendingSafety = nil
            guard let kind = BalanceCommand(rawValue: [UInt8](safety)[3]) else { return }
            if !sendBluetooth(safety, kind: kind, channel: callbackChannel) {
                fail("无法发送紧急停止命令，已断开连接。")
            }
        }
    }

    private func sendBluetooth(_ frame: Data, kind: BalanceCommand,
                               channel: IOBluetoothRFCOMMChannel) -> Bool {
        guard channel.isOpen(), Int(channel.getMTU()) >= frame.count else {
            fail("蓝牙串口已关闭或不支持当前帧长度。")
            return false
        }
        if pendingWrite != nil {
            guard isSafety(kind) else { return false }
            // A disarm request may not replace an emergency stop already waiting.
            if pendingSafety == nil || kind == .emergencyStop { pendingSafety = frame }
            return true
        }
        guard !channel.isTransmissionPaused() else {
            fail("蓝牙串口流控暂停，已断开连接。")
            return false
        }
        // writeAsync can complete after this call returns. Retain the NSData
        // allocation until the completion callback (or channel close).
        let storage = frame as NSData
        writeReference &+= 1
        if writeReference == 0 { writeReference = 1 }
        pendingWrite = PendingWrite(storage: storage, reference: writeReference)
        let result = channel.writeAsync(
            UnsafeMutableRawPointer(mutating: storage.bytes), length: UInt16(storage.length),
            refcon: UnsafeMutableRawPointer(bitPattern: writeReference)
        )
        guard result == kIOReturnSuccess else {
            fail("蓝牙发送失败（\(hex(result))）。")
            return false
        }
        let session = generation
        writeTimeout = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: Self.writeDeadline)
            guard !Task.isCancelled, let self, self.generation == session,
                  self.pendingWrite != nil else { return }
            self.fail("蓝牙发送长时间未完成，已断开连接。")
        }
        return true
    }

    private func isSafety(_ kind: BalanceCommand) -> Bool {
        kind == .emergencyStop || kind == .disarm
    }

    private func beginSerialOpen(path: String, generation session: UUID) {
        // Opening a virtual outgoing serial port may trigger a Bluetooth
        // connection inside the driver. Keep open/configuration off the UI queue.
        let work = DispatchWorkItem { [weak self] in
            let result = Self.prepareSerial(path: path)
            // Resolve/close the descriptor before the next queued open starts.
            // The main actor never waits synchronously for this worker.
            DispatchQueue.main.sync {
                guard let self, self.generation == session, self.status == .connecting else {
                    if case .success(let fd) = result { Darwin.close(fd) }
                    return
                }
                self.serialOpenWork = nil
                switch result {
                case .success(let fd):
                    self.installSerial(fd: fd, generation: session)
                case .failure(let error):
                    self.fail(error.message)
                }
            }
        }
        serialOpenWork = work
        Self.serialOpenQueue.async(execute: work)
    }

    private struct SerialOpenError: Error {
        let message: String
    }

    private nonisolated static func prepareSerial(path: String) -> Result<Int32, SerialOpenError> {
        let fd = Darwin.open(path, O_RDWR | O_NOCTTY | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else {
            return .failure(SerialOpenError(message: "无法打开串行端口（\(String(cString: strerror(errno)))）。"))
        }
        var settings = termios()
        guard ioctl(fd, UInt(TIOCEXCL)) == 0, tcgetattr(fd, &settings) == 0 else {
            let message = String(cString: strerror(errno))
            Darwin.close(fd)
            return .failure(SerialOpenError(message: "串行端口被占用或无法读取配置（\(message)）。"))
        }
        cfmakeraw(&settings)
        // All byte values, including XON/XOFF, belong to the binary protocol.
        settings.c_iflag &= ~tcflag_t(IXON | IXOFF | IXANY)
        settings.c_cflag &= ~tcflag_t(CSIZE | PARENB | PARODD | CSTOPB | CRTSCTS)
        settings.c_cflag |= tcflag_t(CS8 | CREAD | CLOCAL)
        settings.c_cc.16 = 1 // VMIN (nonblocking file descriptor)
        settings.c_cc.17 = 0 // VTIME
        guard cfsetispeed(&settings, speed_t(B9600)) == 0,
              cfsetospeed(&settings, speed_t(B9600)) == 0,
              tcsetattr(fd, TCSANOW, &settings) == 0,
              tcflush(fd, TCIOFLUSH) == 0 else {
            let message = String(cString: strerror(errno))
            Darwin.close(fd)
            return .failure(SerialOpenError(message: "设置串行端口 9600 8N1 失败（\(message)）。"))
        }
        return .success(fd)
    }

    private func installSerial(fd: Int32, generation session: UUID) {
        let source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: .main)
        source.setEventHandler { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.generation == session, self.serialFD == fd else { return }
                self.readSerial(fd)
            }
        }
        source.setCancelHandler { [weak self] in
            _ = Darwin.close(fd)
            MainActor.assumeIsolated {
                guard let self else { return }
                self.serialClosing = false
                if let pending = self.deferredSerialOpen, self.generation == pending.generation,
                   self.status == .connecting {
                    self.deferredSerialOpen = nil
                    self.beginSerialOpen(path: pending.path, generation: pending.generation)
                }
            }
        }
        serialFD = fd
        serialSource = source
        source.resume()
        connected()
    }

    private func readSerial(_ fd: Int32) {
        var buffer = [UInt8](repeating: 0, count: 4096)
        let count = buffer.withUnsafeMutableBytes { Darwin.read(fd, $0.baseAddress!, $0.count) }
        if count > 0 {
            onBytes?(Data(buffer.prefix(count)))
        } else if count == 0 {
            fail("串行端口已断开。")
        } else if errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR {
            fail("串行端口读取失败（\(String(cString: strerror(errno)))）。")
        }
    }

    private func sendSerial(_ frame: Data, kind: BalanceCommand) -> Bool {
        // TIOCOUTQ observes the kernel queue before each nonblocking send.
        // If it has not drained, skip normal frames instead of queuing motion.
        var queued: Int32 = 0
        guard ioctl(serialFD, UInt(TIOCOUTQ), &queued) == 0 else {
            fail("串行端口无法查询发送队列，已断开连接。可尝试原生蓝牙 SPP。")
            return false
        }
        if queued > 0 {
            guard isSafety(kind) else { return stalledSerial() }
            guard tcflush(serialFD, TCOFLUSH) == 0 else {
                fail("无法清空串行端口发送队列，已断开连接。")
                return false
            }
        }
        let size = frame.withUnsafeBytes { Darwin.write(serialFD, $0.baseAddress!, $0.count) }
        if size == frame.count {
            serialStallStarted = nil
            return true
        }
        if size < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) && !isSafety(kind) {
            return stalledSerial()
        }
        // A partial byte stream may leave a corrupt frame on the remote side.
        // Disconnect, letting the remote CRC resynchronization and timeout apply.
        fail("串行端口发送未完成，已断开连接。")
        return false
    }

    private func stalledSerial() -> Bool {
        let now = ProcessInfo.processInfo.systemUptime
        if let started = serialStallStarted {
            if now - started >= 0.15 { fail("串行端口发送队列阻塞，已断开连接。") }
        } else {
            serialStallStarted = now
        }
        return false
    }

    deinit {
        connectTimeout?.cancel()
        writeTimeout?.cancel()
        serialOpenWork?.cancel()
        serialSource?.cancel()
        if let channel {
            _ = channel.setDelegate(nil)
            _ = channel.close()
        }
    }
}

/// The SDK can call its delegate on its own thread. Copy byte data immediately,
/// then marshal every event to the same main queue as BalanceLink's state.
private final class RFCOMMCallbacks: NSObject, IOBluetoothRFCOMMChannelDelegate {
    private weak var owner: BalanceLink?
    let generation: UUID

    init(owner: BalanceLink, generation: UUID) {
        self.owner = owner
        self.generation = generation
    }

    @objc func sdpQueryComplete(_ device: IOBluetoothDevice, status: IOReturn) {
        DispatchQueue.main.async { self.owner?.queried(self, device: device, result: status) }
    }

    func rfcommChannelOpenComplete(_ rfcommChannel: IOBluetoothRFCOMMChannel!, status error: IOReturn) {
        guard let rfcommChannel else { return }
        DispatchQueue.main.async { self.owner?.opened(self, channel: rfcommChannel, result: error) }
    }

    func rfcommChannelClosed(_ rfcommChannel: IOBluetoothRFCOMMChannel!) {
        guard let rfcommChannel else { return }
        DispatchQueue.main.async { self.owner?.closed(self, channel: rfcommChannel) }
    }

    func rfcommChannelData(_ rfcommChannel: IOBluetoothRFCOMMChannel!,
                           data dataPointer: UnsafeMutableRawPointer!, length dataLength: Int) {
        guard let rfcommChannel, let dataPointer, dataLength > 0 else { return }
        let data = Data(bytes: dataPointer, count: dataLength)
        DispatchQueue.main.async { self.owner?.received(self, channel: rfcommChannel, data: data) }
    }

    func rfcommChannelWriteComplete(_ rfcommChannel: IOBluetoothRFCOMMChannel!,
                                    refcon: UnsafeMutableRawPointer!, status error: IOReturn) {
        guard let rfcommChannel, let refcon else { return }
        let reference = UInt(bitPattern: refcon)
        DispatchQueue.main.async {
            self.owner?.wrote(self, channel: rfcommChannel, reference: reference, result: error)
        }
    }

    func rfcommChannelWriteComplete(_ rfcommChannel: IOBluetoothRFCOMMChannel!,
                                    refcon: UnsafeMutableRawPointer!, status error: IOReturn,
                                    bytesWritten length: Int) {
        guard let rfcommChannel, let refcon else { return }
        let reference = UInt(bitPattern: refcon)
        DispatchQueue.main.async {
            self.owner?.wrote(self, channel: rfcommChannel, reference: reference, result: error,
                              bytesWritten: length)
        }
    }
}
