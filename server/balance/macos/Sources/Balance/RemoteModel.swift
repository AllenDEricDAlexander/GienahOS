import AppKit
import Combine
import Foundation

struct DriveVector: Equatable {
    var forward = 0.0
    var turn = 0.0

    static let zero = DriveVector()

    var magnitude: Double { hypot(forward, turn) }
}

struct AnglePoint: Identifiable {
    let id: Int
    let degrees: Double
}

enum DriveCommand: Equatable {
    case stop
    case forward
    case backward
    case left(fast: Bool)
    case right(fast: Bool)
    case forwardLeft
    case forwardRight
    case backwardLeft
    case backwardRight

    var wireASCII: String {
        switch self {
        case .stop: return "$0#"
        case .forward: return "$1#"
        case .backward: return "$2#"
        case .left(let fast): return fast ? "$0,1#" : "$3#"
        case .right(let fast): return fast ? "$0,2#" : "$4#"
        case .forwardLeft: return "$1,1#"
        case .forwardRight: return "$1,2#"
        case .backwardLeft: return "$2,1#"
        case .backwardRight: return "$2,2#"
        }
    }

    var label: String {
        switch self {
        case .stop: return "原地驻留"
        case .forward: return "前进"
        case .backward: return "后退"
        case .left(let fast): return fast ? "快速左旋" : "左转"
        case .right(let fast): return fast ? "快速右旋" : "右转"
        case .forwardLeft: return "左前转向"
        case .forwardRight: return "右前转向"
        case .backwardLeft: return "左后转向"
        case .backwardRight: return "右后转向"
        }
    }

    static func from(vector: DriveVector, fastTurn: Bool = false, radialFast: Bool = true) -> DriveCommand {
        let r = vector.magnitude
        guard r >= 0.16 else { return .stop }
        let angle = atan2(vector.forward, vector.turn) * 180.0 / .pi
        let fast = fastTurn || (radialFast && r >= 0.82)
        switch angle {
        case 67.5...112.5: return .forward
        case 22.5..<67.5: return .forwardRight
        case -22.5..<22.5: return .right(fast: fast)
        case -67.5 ..< -22.5: return .backwardRight
        case -112.5 ..< -67.5: return .backward
        case -157.5 ..< -112.5: return .backwardLeft
        case 112.5..<157.5: return .forwardLeft
        default: return .left(fast: fast)
        }
    }
}

@MainActor
final class BalanceRemote: ObservableObject {
    @Published var selectedID = ""
    @Published private(set) var endpoints: [BalanceEndpoint] = []
    @Published private(set) var status = BalanceLink.Status.disconnected
    @Published private(set) var telemetry: BalanceTelemetry?
    @Published private(set) var history: [AnglePoint] = []
    @Published private(set) var isFresh = false
    @Published private(set) var requestedVector = DriveVector.zero
    @Published private(set) var activeCommand = DriveCommand.stop
    @Published private(set) var pressedKeys = Set<UInt16>()
    @Published var fastTurnEnabled = false {
        didSet { refreshMotion(immediate: true) }
    }
    @Published private(set) var notice = "正在搜索蓝牙模块 BT04-A…"
    @Published private(set) var noticeIsError = false
    @Published private(set) var rxPackets = 0

    private let link: BalanceLink
    private let clock: () -> TimeInterval
    private var parser = BalanceParser()
    private var timer: Timer?
    private var lastArrival: TimeInterval?
    private var lastTxTime: TimeInterval = 0
    private var pendingStopConfirmAt: TimeInterval?
    private var sampleNumber = 0
    private var sequence: UInt8 = 0
    private var joystickVector: DriveVector?
    private var buttonVector: DriveVector?

    init(startTimer: Bool = true,
         autoConnectOnStart: Bool? = nil,
         clock: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
         link: BalanceLink? = nil) {
        self.clock = clock
        self.link = link ?? BalanceLink()
        self.endpoints = self.link.endpoints
        self.status = self.link.status
        self.link.onBytes = { [weak self] data in self?.receive(data) }
        self.link.onEndpoints = { [weak self] list in
            guard let self else { return }
            self.endpoints = list
            if !list.contains(where: { $0.id == self.selectedID }) {
                self.selectedID = list.first(where: \.isNativeModule)?.id ?? list.first?.id ?? ""
            }
        }
        self.link.onStatus = { [weak self] next in
            self?.linkChanged(next)
        }

        if startTimer {
            let heartbeat = Timer(timeInterval: 0.05, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated { self?.tick() }
            }
            RunLoop.main.add(heartbeat, forMode: .common)
            timer = heartbeat
        }
        let shouldAutoConnect = autoConnectOnStart ?? startTimer
        if shouldAutoConnect && self.link.endpoints.isEmpty {
            refreshEndpoints(autoConnect: true)
        } else if !self.link.endpoints.isEmpty {
            selectedID = self.link.endpoints.first(where: \.isNativeModule)?.id ?? self.link.endpoints[0].id
            if shouldAutoConnect, let native = self.link.endpoints.first(where: \.isNativeModule) {
                self.link.connectPersistent(native)
            }
        }
    }

    deinit { timer?.invalidate() }

    var connected: Bool { status.isConnected }

    var connecting: Bool {
        if status == .connecting { return true }
        if case .reconnecting = status { return true }
        return false
    }

    var keepingAlive: Bool { link.keepingAlive }

    var linkLabel: String {
        switch status {
        case .disconnected: return "未连接"
        case .connecting: return "正在连接…"
        case .connected: return isFresh ? "长连接 · 遥测实时" : "长连接 · 已就绪"
        case .reconnecting: return "自动重连中…"
        case .failed: return "连接失败"
        }
    }

    var stateLabel: String {
        guard connected else {
            if case .reconnecting = status { return "重连中" }
            return "未连接"
        }
        guard isFresh, let telemetry else { return "已连接（可直接遥控）" }
        switch telemetry.state {
        case .balancing: return "平衡运行中"
        case .calibrating: return "校准中 \(telemetry.calibrationProgress)%"
        case .locked: return "待机"
        case .linkLost: return "原地自平衡"
        case .jogging: return "点动测试"
        case .recovering: return "恢复中"
        case .fault:
            if telemetry.faultCode == 4 { return "已倾倒 · 扶正自动恢复" }
            return faultLabel ?? "保护停机"
        }
    }

    var faultLabel: String? {
        guard isFresh, let code = telemetry?.faultCode, code != 0 else { return nil }
        switch code {
        case 1: return "IMU 传感器等待恢复"
        case 2: return "周期保护 · 扶正自动恢复"
        case 3: return telemetry?.batteryMV ?? 0 < 5000 ? "仅 USB 供电（未开电池开关）" : "电池欠压保护"
        case 4: return "车身倾倒 · 扶正自动恢复"
        case 5: return "急停已锁定（重启电源恢复）"
        case 6: return "轮速保护"
        case 7: return "输出饱和保护"
        case 8: return "串口校验保护"
        default: return "故障码 \(code)"
        }
    }

    func refreshEndpoints(autoConnect: Bool = false) {
        link.refreshEndpoints()
        if endpoints.isEmpty {
            setNotice("未发现已配对蓝牙模块。请先在 macOS 系统设置 → 蓝牙 中配对 BT04-A。", error: true)
            return
        }
        if selectedID.isEmpty || !endpoints.contains(where: { $0.id == selectedID }) {
            selectedID = endpoints.first(where: \.isNativeModule)?.id ?? endpoints[0].id
        }
        if autoConnect, !connected, !connecting,
           let native = endpoints.first(where: \.isNativeModule) {
            selectedID = native.id
            link.connectPersistent(native)
        } else if !connected && !connecting {
            if let target = endpoints.first(where: { $0.id == selectedID }) {
                setNotice("已就绪：\(target.name)。点击「连接」建立蓝牙长连接。")
            }
        }
    }

    func toggleConnection() {
        if connected || connecting || link.keepingAlive {
            stopMotion()
            link.disconnect()
            setNotice("已主动断开连接。")
        } else {
            if endpoints.isEmpty { refreshEndpoints(autoConnect: false) }
            guard let target = endpoints.first(where: { $0.id == selectedID }) ?? endpoints.first else {
                setNotice("未找到可用蓝牙或串口设备。", error: true)
                return
            }
            selectedID = target.id
            setNotice("正在连接 \(target.name)（长连接自动保活）…")
            link.connectPersistent(target)
        }
    }

    func setJoystick(_ vector: DriveVector) {
        let clamped = clampCircle(vector)
        joystickVector = clamped
        buttonVector = nil
        refreshMotion(immediate: true)
    }

    func releaseJoystick() {
        guard joystickVector != nil else { return }
        joystickVector = nil
        refreshMotion(immediate: true)
    }

    func setDirectionButton(_ vector: DriveVector?) {
        buttonVector = vector.map(clampCircle)
        joystickVector = nil
        refreshMotion(immediate: true)
    }

    @discardableResult
    func handleKey(_ key: UInt16, pressed: Bool) -> Bool {
        let movementKeys: Set<UInt16> = [13, 0, 1, 2, 126, 123, 125, 124]
        if key == 49 { // Space = immediate brake & hold position
            if pressed { stopMotion() }
            return true
        }
        guard movementKeys.contains(key) else { return false }
        if pressed {
            let inserted = pressedKeys.insert(key).inserted
            if inserted {
                joystickVector = nil
                buttonVector = nil
                refreshMotion(immediate: true)
            }
        } else {
            if pressedKeys.remove(key) != nil {
                refreshMotion(immediate: true)
            }
        }
        return true
    }

    func stopMotion() {
        pressedKeys.removeAll()
        joystickVector = nil
        buttonVector = nil
        requestedVector = .zero
        let wasMoving = activeCommand != .stop
        activeCommand = .stop
        if connected {
            _ = link.sendRaw(Data("$0#".utf8))
            lastTxTime = clock()
            pendingStopConfirmAt = wasMoving ? lastTxTime + 0.08 : nil
        } else {
            pendingStopConfirmAt = nil
        }
    }

    func emergencyStop() {
        stopMotion()
        guard connected else { return }
        let token = telemetry?.token ?? 0
        sequence &+= 1
        let frame = BalanceWire.command(.emergencyStop, sequence: sequence, token: token)
        _ = link.sendRaw(Data("$0#".utf8) + frame)
        setNotice("已发送急停锁定指令（小车电机已切断，重启小车电源后恢复自动平衡）。", error: true)
    }

    func windowDidResignActive() {
        if activeCommand != .stop || !pressedKeys.isEmpty || joystickVector != nil || buttonVector != nil {
            stopMotion()
        }
    }

    private func clampCircle(_ v: DriveVector) -> DriveVector {
        let m = hypot(v.forward, v.turn)
        guard m > 1.0 else { return v }
        return DriveVector(forward: v.forward / m, turn: v.turn / m)
    }

    private func computeDesiredVector() -> DriveVector {
        if let joystickVector { return joystickVector }
        if let buttonVector { return buttonVector }
        let fwd = (pressedKeys.contains(13) || pressedKeys.contains(126) ? 1.0 : 0.0)
            - (pressedKeys.contains(1) || pressedKeys.contains(125) ? 1.0 : 0.0)
        let trn = (pressedKeys.contains(2) || pressedKeys.contains(124) ? 1.0 : 0.0)
            - (pressedKeys.contains(0) || pressedKeys.contains(123) ? 1.0 : 0.0)
        return clampCircle(DriveVector(forward: fwd, turn: trn))
    }

    private func refreshMotion(immediate: Bool) {
        let nextVector = computeDesiredVector()
        let nextCommand = DriveCommand.from(
            vector: nextVector,
            fastTurn: fastTurnEnabled,
            radialFast: joystickVector != nil
        )
        let changed = nextCommand != activeCommand
        requestedVector = nextVector
        activeCommand = nextCommand

        guard connected else { return }
        let now = clock()
        if changed {
            _ = link.sendRaw(Data(nextCommand.wireASCII.utf8))
            lastTxTime = now
            pendingStopConfirmAt = (nextCommand == .stop) ? now + 0.08 : nil
        } else if immediate && nextCommand == .stop {
            _ = link.sendRaw(Data("$0#".utf8))
            lastTxTime = now
        }
    }

    func tick() {
        let now = clock()
        if isFresh, let lastArrival, now - lastArrival > 1.2 {
            isFresh = false
        }
        guard connected else { return }

        if let confirmAt = pendingStopConfirmAt, now >= confirmAt {
            pendingStopConfirmAt = nil
            if activeCommand == .stop {
                _ = link.sendRaw(Data("$0#".utf8))
                lastTxTime = now
            }
        } else if activeCommand != .stop, now - lastTxTime >= 0.25 {
            // Lightweight 4 Hz (250 ms) keepalive while actively moving keeps the MCU's
            // 4-second deadman timer fresh using < 20 bytes/sec (zero RFCOMM congestion!).
            _ = link.sendRaw(Data(activeCommand.wireASCII.utf8))
            lastTxTime = now
        }
    }

    private func linkChanged(_ next: BalanceLink.Status) {
        status = next
        switch next {
        case .disconnected:
            resetTelemetry()
        case .connecting:
            resetTelemetry()
        case .connected:
            parser.reset()
            lastTxTime = clock()
            _ = link.sendRaw(Data("$0#".utf8))
            setNotice("蓝牙长连接已建立！可直接使用 W A S D、方向键或拖动摇杆操控。")
        case .reconnecting(let message):
            pressedKeys.removeAll()
            joystickVector = nil
            buttonVector = nil
            requestedVector = .zero
            activeCommand = .stop
            isFresh = false
            setNotice(message, error: true)
        case .failed(let message):
            resetTelemetry()
            setNotice(message, error: true)
        }
    }

    private func resetTelemetry() {
        parser.reset()
        isFresh = false
        lastArrival = nil
        pendingStopConfirmAt = nil
        pressedKeys.removeAll()
        joystickVector = nil
        buttonVector = nil
        requestedVector = .zero
        activeCommand = .stop
    }

    private func receive(_ bytes: Data) {
        guard status.isConnected else { return }
        for frame in parser.appendFrames(bytes) {
            if case .telemetry(let t) = frame {
                telemetry = t
                lastArrival = clock()
                isFresh = true
                rxPackets &+= 1
                sampleNumber &+= 1
                history.append(AnglePoint(id: sampleNumber, degrees: Double(t.angle) / 100.0))
                if history.count > 150 {
                    history.removeFirst(history.count - 150)
                }
            }
        }
    }

    private func setNotice(_ text: String, error: Bool = false) {
        notice = text
        noticeIsError = error
    }
}
