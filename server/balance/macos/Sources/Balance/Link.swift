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
             detail: knownSPP ? "蓝牙 SPP · \(address)" : "蓝牙 · \(address)",
             transport: .classic(address: address))
    }

    static func serial(path: String) -> Self {
        let basename = (path as NSString).lastPathComponent
        let name = basename.hasPrefix("cu.") ? String(basename.dropFirst(3)) : basename
        return Self(id: "serial:" + path, name: name,
                    detail: "串口 · \(path)", transport: .serial(path: path))
    }
}

/// Persistent Bluetooth SPP / Serial link supporting automatic background reconnection
/// and non-destructive RFCOMM flow-control coalescing.
@MainActor
final class BalanceLink: ObservableObject {
    enum Status: Equatable {
        case disconnected
        case connecting
        case connected
        case reconnecting(String)
        case failed(String)

        var isConnected: Bool { self == .connected }
    }

    @Published private(set) var endpoints: [BalanceEndpoint] = [] {
        didSet { onEndpoints?(endpoints) }
    }
    @Published private(set) var status: Status = .disconnected {
        didSet { onStatus?(status) }
    }
    var onBytes: ((Data) -> Void)?
    var onEndpoints: (([BalanceEndpoint]) -> Void)?
    var onStatus: ((Status) -> Void)?

    private var generation = UUID()
    private var pairedDevices: [String: IOBluetoothDevice] = [:]
    private var activeDevice: IOBluetoothDevice?
    private var channel: IOBluetoothRFCOMMChannel?
    private var delegate: RFCOMMCallbacks?
    private var querying = false
    private var retiredQueries: [UUID: RFCOMMCallbacks] = [:]
    private var connectTimeout: Task<Void, Never>?
    private var writeTimeout: Task<Void, Never>?
    private var reconnectTask: Task<Void, Never>?
    private var desiredEndpoint: BalanceEndpoint?

    private struct PendingWrite {
        let storage: NSData
        let reference: UInt
    }
    private var pendingWrite: PendingWrite?
    private var writeReference: UInt = 0
    /// Coalesced latest outgoing payload while an RFCOMM write is in flight or paused.
    private var queuedPayload: Data?

    private var serialFD: Int32 = -1
    private var serialSource: DispatchSourceRead?
    private var serialOpenWork: DispatchWorkItem?
    private var serialClosing = false
    private var deferredSerialOpen: (path: String, generation: UUID)?

    private static let sppUUID = IOBluetoothSDPUUID(uuid16: 0x1101)!
    /// Tolerant RFCOMM write watchdog (5s) so normal Bluetooth sniff/retransmission never drops the link.
    private static let writeDeadline: UInt64 = 5_000_000_000
    private static let serialOpenQueue = DispatchQueue(label: "GienahBalance.serial-open")
    private let reconnectDelay: UInt64

    init(endpoints: [BalanceEndpoint] = [],
         reconnectDelayNanoseconds: UInt64 = 1_500_000_000) {
        self.endpoints = endpoints
        self.reconnectDelay = reconnectDelayNanoseconds
    }

    var keepingAlive: Bool { desiredEndpoint != nil }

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
        if !status.isConnected, status != .connecting, desiredEndpoint == nil {
            if denied {
                status = .failed("蓝牙权限未开启。请在系统设置 → 隐私与安全性 → 蓝牙中允许本应用。")
            } else if case .failed = status {
                status = .disconnected
            }
        }
    }

    /// Open a persistent long connection that automatically reconnects if the radio link drops.
    func connectPersistent(_ endpoint: BalanceEndpoint) {
        desiredEndpoint = endpoint
        reconnectTask?.cancel()
        reconnectTask = nil
        openAttempt(endpoint)
    }

    /// Single-attempt connection entry point (also used by unit tests).
    func connect(_ endpoint: BalanceEndpoint) {
        desiredEndpoint = nil
        reconnectTask?.cancel()
        reconnectTask = nil
        openAttempt(endpoint)
    }

    private func openAttempt(_ endpoint: BalanceEndpoint) {
        teardownTransport()
        if !endpoints.contains(endpoint) {
            refreshEndpoints()
        }
        guard endpoints.contains(endpoint) else {
            handleDrop("设备未就绪，正在等待重连…", permanentIfNotPersistent: "设备列表已更新，请重新选择设备。")
            return
        }
        status = desiredEndpoint != nil && status != .disconnected ? .reconnecting("正在连接 \(endpoint.name)…") : .connecting
        let session = generation
        switch endpoint.transport {
        case .classic(let address):
            let device = pairedDevices[address] ?? IOBluetoothDevice(addressString: address)
            guard let device, device.isPaired() else {
                desiredEndpoint = nil
                teardownTransport()
                status = .failed("请先在系统蓝牙设置中配对 \(endpoint.name)。")
                return
            }
            activeDevice = device
            let callbacks = RFCOMMCallbacks(owner: self, generation: session)
            delegate = callbacks
            if let channelID = sppChannelID(device) {
                openChannel(device, channelID: channelID, callbacks: callbacks)
            } else {
                guard retiredQueries.count < 8 else {
                    handleDrop("蓝牙服务查询繁忙，稍后自动重试…", permanentIfNotPersistent: "蓝牙服务查询繁忙，请稍后重试。")
                    return
                }
                querying = true
                let result = device.performSDPQuery(callbacks)
                if result != kIOReturnSuccess {
                    querying = false
                    handleDrop("蓝牙模块未响应，正在自动重连…", permanentIfNotPersistent: "无法查询蓝牙串口服务（\(hex(result))）。")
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
        guard generation == session, isOpening else { return }
        connectTimeout = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 12_000_000_000)
            guard !Task.isCancelled, let self, self.generation == session, self.isOpening else { return }
            self.handleDrop("连接超时，正在自动重连…", permanentIfNotPersistent: "连接超时。请确认小车已通电且蓝牙未被占用。")
        }
    }

    private var isOpening: Bool {
        if status == .connecting { return true }
        if case .reconnecting = status { return true }
        return false
    }

    func disconnect() {
        desiredEndpoint = nil
        reconnectTask?.cancel()
        reconnectTask = nil
        teardownTransport()
        status = .disconnected
    }

    private func teardownTransport() {
        generation = UUID()
        connectTimeout?.cancel()
        connectTimeout = nil
        writeTimeout?.cancel()
        writeTimeout = nil
        queuedPayload = nil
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
        activeDevice = nil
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
    }

    /// Validated 20-byte binary command sender (preserves wire-protocol compatibility).
    @discardableResult
    func send(_ frame: Data) -> Bool {
        guard status.isConnected, frame.count == BalanceWire.commandLength else { return false }
        let bytes = [UInt8](frame)
        guard bytes.starts(with: BalanceWire.header),
              BalanceCommand(rawValue: bytes[3]) != nil,
              BalanceWire.crc16(bytes.prefix(18)) == (UInt16(bytes[18]) | UInt16(bytes[19]) << 8)
        else { return false }
        return sendRaw(frame)
    }

    /// Raw packet sender for compact `$...#` remote control commands and urgent frames.
    /// Never disconnects on temporary RFCOMM flow-control pauses; coalesces to the latest frame.
    @discardableResult
    func sendRaw(_ payload: Data) -> Bool {
        guard status.isConnected, !payload.isEmpty else { return false }
        if let channel {
            return sendBluetoothRaw(payload, channel: channel)
        }
        guard serialFD >= 0 else { return false }
        return sendSerialRaw(payload)
    }

    private func handleDrop(_ retryMessage: String, permanentIfNotPersistent: String) {
        let target = desiredEndpoint
        teardownTransport()
        if let target {
            status = .reconnecting(retryMessage)
            reconnectTask?.cancel()
            let delay = reconnectDelay
            reconnectTask = Task { @MainActor [weak self] in
                try? await Task.sleep(nanoseconds: delay)
                guard !Task.isCancelled, let self, self.desiredEndpoint == target else { return }
                self.openAttempt(target)
            }
        } else {
            status = .failed(permanentIfNotPersistent)
        }
    }

    private func markConnected() {
        connectTimeout?.cancel()
        connectTimeout = nil
        reconnectTask?.cancel()
        reconnectTask = nil
        status = .connected
    }

    private func hex(_ result: IOReturn) -> String {
        String(format: "0x%08X", UInt32(bitPattern: result))
    }

    fileprivate func queried(_ sender: RFCOMMCallbacks, device: IOBluetoothDevice, result: IOReturn) {
        retiredQueries.removeValue(forKey: sender.generation)
        guard sender.generation == generation, querying, isOpening else { return }
        querying = false
        guard result == kIOReturnSuccess else {
            handleDrop("蓝牙服务查询未就绪，自动重试中…", permanentIfNotPersistent: "蓝牙服务查询失败（\(hex(result))）。")
            return
        }
        guard let channelID = sppChannelID(device) else {
            desiredEndpoint = nil
            teardownTransport()
            status = .failed("该设备未提供经典蓝牙 SPP 串口服务。")
            return
        }
        openChannel(device, channelID: channelID, callbacks: sender)
    }

    private func sppChannelID(_ device: IOBluetoothDevice) -> BluetoothRFCOMMChannelID? {
        var channelID: BluetoothRFCOMMChannelID = 0
        if let service = device.getServiceRecord(for: Self.sppUUID),
           service.getRFCOMMChannelID(&channelID) == kIOReturnSuccess,
           (1...30).contains(channelID) {
            return channelID
        }
        return nil
    }

    private func openChannel(_ device: IOBluetoothDevice, channelID: BluetoothRFCOMMChannelID,
                             callbacks: RFCOMMCallbacks) {
        var opened: IOBluetoothRFCOMMChannel?
        let result = device.openRFCOMMChannelAsync(&opened, withChannelID: channelID, delegate: callbacks)
        guard result == kIOReturnSuccess, let opened else {
            handleDrop("蓝牙通道正忙，正在自动重连…", permanentIfNotPersistent: "无法打开蓝牙串口（\(hex(result))）。")
            return
        }
        channel = opened
    }

    fileprivate func opened(_ sender: RFCOMMCallbacks, channel callbackChannel: IOBluetoothRFCOMMChannel,
                            result: IOReturn) {
        guard sender.generation == generation, callbackChannel === channel, isOpening else {
            return
        }
        guard result == kIOReturnSuccess, callbackChannel.isOpen(),
              callbackChannel.getMTU() >= BalanceWire.commandLength else {
            handleDrop("蓝牙握手未完成，正在自动重连…", permanentIfNotPersistent: "蓝牙串口打开失败（\(hex(result))）。")
            return
        }
        markConnected()
    }

    fileprivate func closed(_ sender: RFCOMMCallbacks, channel callbackChannel: IOBluetoothRFCOMMChannel) {
        guard sender.generation == generation, callbackChannel === channel else { return }
        handleDrop("蓝牙连接中断，正在自动重连…", permanentIfNotPersistent: "蓝牙连接已断开。")
    }

    fileprivate func received(_ sender: RFCOMMCallbacks, channel callbackChannel: IOBluetoothRFCOMMChannel,
                              data: Data) {
        guard sender.generation == generation, callbackChannel === channel, status.isConnected else { return }
        onBytes?(data)
    }

    fileprivate func flowControlChanged(_ sender: RFCOMMCallbacks, channel callbackChannel: IOBluetoothRFCOMMChannel) {
        guard sender.generation == generation, callbackChannel === channel, status.isConnected else { return }
        flushQueuedBluetooth(callbackChannel)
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
            handleDrop("蓝牙发送异常，正在自动重连…", permanentIfNotPersistent: "蓝牙发送未完成（\(hex(result))）。")
            return
        }
        flushQueuedBluetooth(callbackChannel)
    }

    private func flushQueuedBluetooth(_ activeChannel: IOBluetoothRFCOMMChannel) {
        guard pendingWrite == nil, !activeChannel.isTransmissionPaused(),
              let next = queuedPayload else { return }
        queuedPayload = nil
        _ = sendBluetoothRaw(next, channel: activeChannel)
    }

    private func sendBluetoothRaw(_ payload: Data, channel: IOBluetoothRFCOMMChannel) -> Bool {
        guard channel.isOpen() else {
            handleDrop("蓝牙通道已关闭，正在自动重连…", permanentIfNotPersistent: "蓝牙串口已关闭。")
            return false
        }
        let mtu = max(20, Int(channel.getMTU()))
        guard payload.count <= mtu else { return false }

        // If an async write is still in flight or RFCOMM credits are paused,
        // coalesce to the latest command instead of dropping the connection!
        if pendingWrite != nil || channel.isTransmissionPaused() {
            queuedPayload = payload
            return true
        }

        let storage = payload as NSData
        writeReference &+= 1
        if writeReference == 0 { writeReference = 1 }
        pendingWrite = PendingWrite(storage: storage, reference: writeReference)
        let result = channel.writeAsync(
            UnsafeMutableRawPointer(mutating: storage.bytes),
            length: UInt16(storage.length),
            refcon: UnsafeMutableRawPointer(bitPattern: writeReference)
        )
        guard result == kIOReturnSuccess else {
            pendingWrite = nil
            handleDrop("蓝牙写入异常，正在自动重连…", permanentIfNotPersistent: "蓝牙发送失败（\(hex(result))）。")
            return false
        }
        let session = generation
        writeTimeout = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: Self.writeDeadline)
            guard !Task.isCancelled, let self, self.generation == session,
                  self.pendingWrite != nil else { return }
            self.handleDrop("蓝牙链路无响应，正在自动重连…", permanentIfNotPersistent: "蓝牙发送超时，已断开连接。")
        }
        return true
    }

    private func beginSerialOpen(path: String, generation session: UUID) {
        let work = DispatchWorkItem { [weak self] in
            let result = Self.prepareSerial(path: path)
            DispatchQueue.main.sync {
                guard let self, self.generation == session, self.isOpening else {
                    if case .success(let fd) = result { Darwin.close(fd) }
                    return
                }
                self.serialOpenWork = nil
                switch result {
                case .success(let fd):
                    self.installSerial(fd: fd, generation: session)
                case .failure(let error):
                    self.handleDrop("串口暂不可用，自动重试中…", permanentIfNotPersistent: error.message)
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
        settings.c_iflag &= ~tcflag_t(IXON | IXOFF | IXANY)
        settings.c_cflag &= ~tcflag_t(CSIZE | PARENB | PARODD | CSTOPB | CRTSCTS)
        settings.c_cflag |= tcflag_t(CS8 | CREAD | CLOCAL)
        settings.c_cc.16 = 1
        settings.c_cc.17 = 0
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
                   self.isOpening {
                    self.deferredSerialOpen = nil
                    self.beginSerialOpen(path: pending.path, generation: pending.generation)
                }
            }
        }
        serialFD = fd
        serialSource = source
        source.resume()
        markConnected()
    }

    private func readSerial(_ fd: Int32) {
        var buffer = [UInt8](repeating: 0, count: 4096)
        let count = buffer.withUnsafeMutableBytes { Darwin.read(fd, $0.baseAddress!, $0.count) }
        if count > 0 {
            onBytes?(Data(buffer.prefix(count)))
        } else if count == 0 {
            handleDrop("串行端口已断开，正在重连…", permanentIfNotPersistent: "串行端口已断开。")
        } else if errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR {
            handleDrop("串口读取中断，正在重连…", permanentIfNotPersistent: "串行端口读取失败（\(String(cString: strerror(errno)))）。")
        }
    }

    private func sendSerialRaw(_ payload: Data) -> Bool {
        let size = payload.withUnsafeBytes { Darwin.write(serialFD, $0.baseAddress!, $0.count) }
        if size == payload.count {
            return true
        }
        if size < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) {
            return false
        }
        handleDrop("串口写入中断，正在重连…", permanentIfNotPersistent: "串行端口发送未完成，已断开连接。")
        return false
    }

    deinit {
        connectTimeout?.cancel()
        writeTimeout?.cancel()
        reconnectTask?.cancel()
        serialOpenWork?.cancel()
        serialSource?.cancel()
        if let channel {
            _ = channel.setDelegate(nil)
            _ = channel.close()
        }
    }
}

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

    func rfcommChannelFlowControlChanged(_ rfcommChannel: IOBluetoothRFCOMMChannel!) {
        guard let rfcommChannel else { return }
        DispatchQueue.main.async { self.owner?.flowControlChanged(self, channel: rfcommChannel) }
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
