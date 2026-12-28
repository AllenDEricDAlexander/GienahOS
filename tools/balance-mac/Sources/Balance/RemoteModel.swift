import AppKit
import Combine
import Foundation

struct DriveVector: Equatable {
    var forward = 0.0
    var turn = 0.0

    static let zero = DriveVector()

    var wireValues: [Int16] {
        [
            Int16((max(-1, min(1, forward)) * 1000).rounded()),
            Int16((max(-1, min(1, turn)) * 1000).rounded())
        ]
    }
}

enum RemotePage: String, CaseIterable, Identifiable {
    case drive = "驾驶"
    case tuning = "标定与调参"
    case recovery = "起身与平衡"
    var id: String { rawValue }
}

struct AnglePoint: Identifiable {
    let id: Int
    let degrees: Double
}

enum RemoteAction: Equatable {
    case arm, disarm, stop, recalibrate, configure(BalanceConfig, requiresAngleKi: Bool), jog(Int, Int, JogMode), recover(RecoveryMode)

    var waitingText: String {
        switch self {
        case .arm: return "等待启用反馈"
        case .disarm: return "等待锁定反馈"
        case .stop: return "等待急停反馈"
        case .recalibrate: return "等待校准反馈"
        case .configure: return "等待参数回读"
        case .jog: return "等待点动指令回执"
        case .recover: return "等待起身指令回执"
        }
    }
}

/// A diagnostic result has no token and grants no driving permission. Match
/// only the most recent successfully submitted pulse, once and within its
/// response window. Connection and endpoint changes discard this expectation.
struct JogReportExpectation {
    let sequence: UInt8
    let wheel: Int
    let target: Int16
    let sentAt: TimeInterval
    let mode: JogMode
    private(set) var pulse: BalanceJogReport?
    private var observationCandidate: BalanceObservationReport?

    init(sequence: UInt8, wheel: Int, target: Int16, sentAt: TimeInterval, mode: JogMode = .normal) {
        self.sequence = sequence
        self.wheel = wheel
        self.target = target
        self.sentAt = sentAt
        self.mode = mode
    }

    static let responseWindow = 4.5

    var observation: BalanceObservationReport? { pulse != nil ? observationCandidate : nil }
    var complete: Bool { pulse != nil && (mode != .observation || observation != nil) }

    func matches(_ report: BalanceJogReport, now: TimeInterval) -> Bool {
        (0...Self.responseWindow).contains(now - sentAt) && report.sequence == sequence &&
        Int(report.wheel) == wheel && report.target == target
    }

    mutating func accept(_ report: BalanceJogReport, now: TimeInterval) -> Bool {
        guard pulse == nil, matches(report, now: now) else { return false }
        pulse = report
        return true
    }

    mutating func accept(_ report: BalanceObservationReport, now: TimeInterval) -> Bool {
        guard mode == .observation, observationCandidate == nil,
              (0...Self.responseWindow).contains(now - sentAt),
              report.sequence == sequence, Int(report.wheel) == wheel else { return false }
        observationCandidate = report
        return true
    }
}

struct RecoveryExpectation {
    static let responseWindow: TimeInterval = 2.5
    let sequence: UInt8
    let mode: RecoveryMode
    let sentToken: UInt16
    let sentAt: TimeInterval
    var canceled = false
    var report: BalanceRecoveryReport?

    func matches(_ candidate: BalanceRecoveryReport, currentToken: UInt16, now: TimeInterval) -> Bool {
        let advance = candidate.token &- sentToken
        return (0...Self.responseWindow).contains(now - sentAt) &&
            candidate.sequence == sequence && candidate.recoveryMode == mode &&
            (1...32767).contains(advance) && candidate.nearTelemetryToken(currentToken)
    }

    func permitsTakeover(telemetry: BalanceTelemetry, foreground: Bool) -> Bool {
        guard !canceled, foreground, mode == .selfRise, let report,
              report.result == .balanceAcquired, report.stage == .finished, report.recoveryMode == mode,
              report.sequence == sequence, (1...32767).contains(report.token &- sentToken),
              report.nearTelemetryToken(telemetry.token),
              telemetry.token &- report.token < 32768,
              telemetry.sequence &- sequence < 128 else { return false }
        return telemetry.state == .balancing && telemetry.heartbeatValid && telemetry.faultCode == 0
    }
}

enum FaultZeroEvidence: Equatable {
    case crossed, observedZero, unconfirmed

    /// Only contiguous 20 ms samples can establish crossing evidence. A
    /// zero-valued sample between opposite signs also establishes a crossing.
    static func inspect(_ samples: [BalanceFaultSample], zeroAngle: Int16) -> FaultZeroEvidence {
        var lastIndex: UInt8?
        var lastNonzero: Int?
        var observedZero = false
        for sample in samples.sorted(by: { $0.sampleIndex > $1.sampleIndex }) {
            if let lastIndex, Int(lastIndex) - Int(sample.sampleIndex) != 1 { lastNonzero = nil }
            lastIndex = sample.sampleIndex
            let relative = Int(sample.rollCD) - Int(zeroAngle)
            if relative == 0 {
                observedZero = true
            } else {
                if let lastNonzero, (lastNonzero < 0) != (relative < 0) { return .crossed }
                lastNonzero = relative
            }
        }
        return observedZero ? .observedZero : .unconfirmed
    }

    var label: String {
        switch self {
        case .crossed: return "连续样本显示跨过直立零点"
        case .observedZero: return "采到直立零点，未确认跨越"
        case .unconfirmed: return "已收样本中未确认过零"
        }
    }
}

@MainActor
final class BalanceRemote: ObservableObject {
    @Published private(set) var endpoints: [BalanceEndpoint] = []
    @Published private(set) var status = BalanceLink.Status.disconnected
    @Published var selectedID = "" {
        didSet {
            if oldValue != selectedID {
                requestRecoveryStop()
                resetJogSession()
                resetRecoverySession()
                clearFaultSamples()
            }
        }
    }
    @Published private(set) var demoMode = false
    @Published private(set) var page = RemotePage.drive
    @Published private(set) var telemetry: BalanceTelemetry?
    @Published private(set) var isFresh = false
    @Published private(set) var history: [AnglePoint] = []
    @Published private(set) var requestedVector = DriveVector.zero
    @Published private(set) var lastSentVector = DriveVector.zero
    @Published var speedLimit = 0.35
    @Published var draft = BalanceConfig() {
        didSet { followingVehicleConfig = false }
    }
    @Published private(set) var followingVehicleConfig = true
    @Published private(set) var hasPreset = false
    @Published private(set) var pendingAction: RemoteAction?
    @Published private(set) var notice = "刷新设备列表，选择小车的经典蓝牙 SPP，点击「连接」读取状态。"
    @Published private(set) var noticeIsError = false
    @Published private(set) var motionPermit = false
    @Published private(set) var jogMode = JogMode.normal
    @Published private(set) var lastJogReport: BalanceJogReport?
    @Published private(set) var lastObservationReport: BalanceObservationReport?
    @Published private(set) var recoveryReport: BalanceRecoveryReport?
    @Published private(set) var currentRecoveryReport: BalanceRecoveryReport?
    @Published private(set) var currentRecoveryDiagnostics: BalanceRecoveryDiagnostics?
    @Published private(set) var faultSamples: [BalanceFaultSample] = []
    // The two official profiles share wire gain units, not the board defaults.
    @Published private(set) var draftUsesDirect0327 = false

    private let link: BalanceLink
    private let clock: () -> TimeInterval
    private let preferences: UserDefaults
    private var subscriptions = Set<AnyCancellable>()
    private var parser = BalanceParser()
    private var sequence: UInt8 = 0
    private var lastToken: UInt16?
    private var lastArrival: TimeInterval?
    private var actionStarted: TimeInterval = 0
    private var pendingSequence: UInt8?
    private struct QueuedAction {
        let action: RemoteAction
        let command: BalanceCommand
        let flag: UInt8
        let values: [Int16]
        let armRoute: BalanceStart.Route
        let directProfile: Bool
    }
    private var queuedAction: QueuedAction?
    private var neutralSince: TimeInterval?
    private var lastHeartbeat: TimeInterval?
    private var autoNeutral = AutoNeutralSync()
    private var automaticDrivePermit = false
    private var autoTakeoverInhibited = false
    private var heldDirectionKeys = Set<UInt16>()
    @Published private var active = true
    private var timer: Timer?
    private var keys = Set<UInt16>()
    private var joystick: DriveVector?
    private var suppressJoystickUntilRelease = false
    private var sampleNumber = 0
    private var demo = DemoVehicle()
    private var demoTick = 0
    private var transportWriteFailed = false
    private var jogExpectation: JogReportExpectation?
    private var jogCooldownUntil: TimeInterval = 0
    private var jogStopRequested = false
    private var disconnectDeadline: TimeInterval?
    private var demoAfterDisconnect = false
    // A submitted transport write is not a vehicle acknowledgement. Keep
    // the unresolved safety intent even when a link error resets the session.
    private var unconfirmedSafetyStop: RemoteAction?
    @Published private var balanceStart: BalanceStart?
    private var recoveryReportArrival: TimeInterval?
    private var recoveryExpectation: RecoveryExpectation?
    private var recoveryCooldownUntil: TimeInterval = 0
    private var recoveryStopRequested = false
    private var recoveryOwnedBalance = false

    init(startTimer: Bool = true, clock: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
         preferences: UserDefaults = .standard, link: BalanceLink? = nil) {
        self.clock = clock
        self.preferences = preferences
        self.link = link ?? BalanceLink()
        hasPreset = readPreset() != nil
        self.link.onBytes = { [weak self] data in self?.receive(data) }
        self.link.$endpoints.sink { [weak self] endpoints in
            guard let self else { return }
            self.endpoints = endpoints
            if !endpoints.contains(where: { $0.id == self.selectedID }) {
                self.selectedID = ""
            }
        }.store(in: &subscriptions)
        self.link.$status.sink { [weak self] next in self?.linkChanged(next) }
            .store(in: &subscriptions)
        if startTimer {
            let heartbeat = Timer(timeInterval: 0.05, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated { self?.tick() }
            }
            RunLoop.main.add(heartbeat, forMode: .common)
            timer = heartbeat
        }
    }

    deinit { timer?.invalidate() }

    var connected: Bool { demoMode || status.isConnected }

    var connecting: Bool {
        if case .connecting = status { return true }
        return false
    }

    var armAllowed: Bool {
        guard active, connected, isFresh, !configDirty, pendingAction == nil, disconnectDeadline == nil,
              !recoveryInFlight, neutralReady, requestedVector == .zero, lastSentVector == .zero,
              let telemetry, telemetry.canArm, telemetry.heartbeatValid else {
            return false
        }
        return telemetry.state == .locked || telemetry.state == .linkLost
    }

    var canDrive: Bool {
        active && page == .drive && connected && isFresh && pendingAction == nil && disconnectDeadline == nil &&
        !recoveryInFlight && motionPermit && telemetry?.state == .balancing && telemetry?.heartbeatValid == true
    }

    var canTune: Bool {
        active && connected && isFresh && neutralReady && pendingAction == nil &&
            disconnectDeadline == nil && !recoveryInFlight && telemetry?.state == .locked &&
            configurationProfileKnown && directMode?.allowsManualArm != false
    }

    var supportsStartJog: Bool { connected && isFresh && telemetry?.supportsStartJog == true }
    var supportsObservationJog: Bool { connected && isFresh && telemetry?.supportsObservationJog == true }

    var supportedJogModes: [JogMode] {
        JogMode.allCases.filter { mode in
            mode == .normal || (connected && isFresh && telemetry?.supportsJogMode(mode) == true)
        }
    }

    var canJog: Bool {
        canTune && !configDirty && telemetry?.canJog == true &&
            clock() >= jogCooldownUntil && supportedJogModes.contains(jogMode)
    }

    func setJogMode(_ mode: JogMode) {
        guard canTune, supportedJogModes.contains(mode) else { return }
        jogMode = mode
    }

    private func resetJogSession() {
        jogMode = .normal
        jogExpectation = nil
        lastJogReport = nil
        lastObservationReport = nil
        jogCooldownUntil = 0
        jogStopRequested = false
    }

    private var jogMayBeActive: Bool {
        if isFresh && telemetry?.state == .jogging { return true }
        guard lastJogReport == nil, let expectation = jogExpectation else { return false }
        // Before the first pulse telemetry, a command accepted by the link can
        // already be running on the MCU. Allow for transport and cutoff latency.
        return clock() - expectation.sentAt <= Double(expectation.mode.durationMS) / 1000 + 0.15
    }

    private func requestJogStop() {
        guard connected, jogMayBeActive, !jogStopRequested else { return }
        disarm()
    }

    private func resetRecoverySession() {
        balanceStart = nil
        recoveryReport = nil
        currentRecoveryReport = nil
        currentRecoveryDiagnostics = nil
        recoveryReportArrival = nil
        recoveryExpectation = nil
        recoveryCooldownUntil = 0
        recoveryStopRequested = false
        recoveryOwnedBalance = false
        revokeAutomaticDrive()
    }

    private var recoveryInFlight: Bool {
        if waitingForBalance { return true }
        if isFresh && telemetry?.state == .recovering { return true }
        return recoveryExpectation != nil
    }

    private var recoveryStopEligible: Bool {
        recoveryInFlight || (recoveryOwnedBalance && telemetry?.state == .balancing)
    }

    var recoveryCapabilityFresh: Bool {
        guard !demoMode, connected, isFresh, let telemetry, let report = recoveryReport,
              let arrival = recoveryReportArrival else { return false }
        return report.nearTelemetryToken(telemetry.token) && (0...0.75).contains(clock() - arrival)
    }

    var waitingForBalance: Bool { balanceStart != nil }

    var isDirect0327: Bool { !demoMode && recoveryReport?.isDirect0327 == true }
    var directMode: DirectBalanceMode? { isDirect0327 ? recoveryReport?.directMode ?? .manual : nil }
    var automaticBalanceRunning: Bool {
        connected && isFresh && recoveryCapabilityFresh && directMode == .automaticBalancing &&
            telemetry?.state == .balancing && telemetry?.faultCode == 0
    }

    var automaticRecoveryWarning: String? {
        guard isFresh, telemetry?.hasRecoveryFault == true,
              directMode == .automaticRecovering || directMode == .automaticBalancing else { return nil }
        if recoveryCapabilityFresh && directMode == .automaticRecovering {
            return "已停转 · 扶正会自动出力"
        }
        // Ordinary fault telemetry can arrive before its capability marker.
        return "已停转 · 扶正可能自动出力"
    }

    var startBalanceButtonTitle: String {
        if directMode == .automaticRecovering {
            return recoveryCapabilityFresh && telemetry?.hasRecoveryFault == true ? "等待扶正恢复" : "等待状态更新"
        }
        if directMode == .automaticWaiting {
            return recoveryCapabilityFresh && telemetry?.faultCode == 0 ? "等待自动启动" : "等待状态更新"
        }
        if directMode == .automaticBalancing {
            return automaticBalanceRunning ? "自动闭环运行" : "等待状态更新"
        }
        return "启动平衡"
    }

    private var automaticDriveHealthy: Bool {
        guard active, page == .drive, connected, recentCommandToken, !autoTakeoverInhibited,
              pendingAction == nil, disconnectDeadline == nil, let telemetry else { return false }
        return BalanceStart.automaticDriveHealthy(telemetry, report: recoveryReport,
            capabilityFresh: recoveryCapabilityFresh, configMatches: !configDirty)
    }

    private func revokeAutomaticDrive() {
        if automaticDrivePermit || directMode?.allowsManualArm == false {
            motionPermit = false
            clearInputs()
        }
        automaticDrivePermit = false
        autoNeutral.reset()
    }

    private func synchronizeAutomaticDrive() {
        guard directMode == .automaticBalancing else {
            if automaticDrivePermit { revokeAutomaticDrive() }
            return
        }
        guard automaticDriveHealthy else {
            if automaticDrivePermit || motionPermit { revokeAutomaticDrive() }
            return
        }
        guard !automaticDrivePermit, let telemetry else { return }
        let acknowledged = autoNeutral.confirmed(by: telemetry, now: clock())
        guard acknowledged, neutralReady, requestedVector == .zero, lastSentVector == .zero,
              heldDirectionKeys.isEmpty, !suppressJoystickUntilRelease else { return }
        clearInputs()
        automaticDrivePermit = true
        motionPermit = true
        setNotice("车端自动闭环已运行，零心跳同步完成。可以使用新输入驾驶。")
    }

    /// Official units are shared by two firmware profiles. Do not permit a
    /// profile-specific write or default restoration before receiving its side
    /// frame; a stale report cannot turn direct control into the old route.
    var configurationProfileKnown: Bool {
        if !connected || demoMode { return true }
        guard let telemetry, isFresh else { return false }
        return !telemetry.config.isOfficial || recoveryCapabilityFresh
    }

    private var balanceStartRoute: BalanceStart.Route {
        BalanceStart.route(telemetry: telemetry, hasRecoveryReport: recoveryReport != nil,
                           demoMode: demoMode, sampleCount: sampleNumber, isDirect0327: isDirect0327, directMode: directMode)
    }

    // An official marker or a previously received capability report prevents
    // an automatic start from silently falling back to the old arm command.
    var startBalanceUsesRecovery: Bool { balanceStartRoute == .recovery }

    private var startContextValid: Bool {
        active && connected && !demoMode && isFresh && disconnectDeadline == nil &&
        pendingAction == nil && recoveryExpectation == nil && !configDirty &&
        requestedVector == .zero && lastSentVector == .zero &&
        telemetry.map(BalanceStart.safeToWait) == true
    }

    private var directArmReady: Bool {
        guard isDirect0327, let telemetry else { return false }
        return BalanceStart.directArmReady(telemetry, capabilityFresh: recoveryCapabilityFresh)
    }

    private var allowArmRoute: Bool {
        switch balanceStartRoute {
        case .legacyArm: return true
        case .direct0327Arm: return directArmReady
        case .identifying, .recovery, .direct0327Automatic: return false
        }
    }

    var canStartBalance: Bool {
        guard !waitingForBalance else { return false }
        switch balanceStartRoute {
        case .identifying, .direct0327Automatic: return false
        case .legacyArm: return armAllowed
        case .direct0327Arm: return armAllowed && directArmReady
        case .recovery:
            return startContextValid && recoveryCapabilityFresh && clock() >= recoveryCooldownUntil
        }
    }

    var balanceStartHint: String {
        guard connected, isFresh, let t = telemetry else {
            return demoMode ? "等待演示状态" :
                "新版 0327 电池冷启动可能立即出力，请先做好防倒、防窜软限位"
        }
        if let automaticRecoveryWarning { return automaticRecoveryWarning }
        if let faultLabel { return faultLabel }
        if directMode == .automaticRecovering { return "等待车端更新恢复状态 · 扶正可能自动出力" }
        if directMode == .automaticBalancing && t.state == .balancing {
            if !recoveryCapabilityFresh { return "车端报告闭环运行 · 等待模式更新" }
            if configDirty { return "自动闭环运行 · 请同步车端参数" }
            if autoTakeoverInhibited { return "驾驶已锁定 · 等待停机回执" }
            return automaticDrivePermit ? "自动闭环运行 · 可以操控" :
                "自动闭环运行 · 松开方向键和摇杆，等待零心跳同步"
        }
        if t.state == .balancing { return "正在平衡" }
        if t.state == .calibrating {
            return "静态校准 \(t.calibrationProgress)% · 保持静止" +
                (directMode == .automaticWaiting ? "，校准后可能自动出力" : "")
        }
        if directMode == .automaticWaiting {
            if !recoveryCapabilityFresh { return "等待车端更新自动平衡状态" }
            if !(10500...12900).contains(Int(t.batteryMV)) {
                return String(format: "等待动力电压正常（当前 %.2f V）", Double(t.batteryMV) / 1000)
            }
            return "等待扶正和车身稳定 · 就绪后自动出力"
        }
        if t.state == .recovering || recoveryExpectation != nil { return "正在起身，保持窗口在前台" }
        let permitted = recoveryCapabilityFresh && recoveryReport?.permits(.selfRise) == true
        let hint = BalanceStart.waitHint(t, permitted: permitted)
        if !(10500...12900).contains(Int(t.batteryMV)) { return hint }
        if configDirty { return "请先同步车端参数" }
        if let balanceStart {
            let left = max(0, Int(ceil(BalanceStart.window - (clock() - balanceStart.started))))
            return "\(hint) · 剩余 \(left) 秒"
        }
        if t.state == .linkLost { return "等待重新接管" }
        if isDirect0327 {
            if !recoveryCapabilityFresh { return "等待车端更新直立模式能力" }
            if !t.heartbeatValid { return "等待车端确认蓝牙心跳" }
            if !directArmReady || !armAllowed {
                let offset = Double(Int(t.angle) - Int(t.config.zeroAngle)) / 100
                if abs(offset) > 1.5 {
                    return String(format: "偏离直立 %+.2f°，请调到 ±1.5° 以内", offset)
                }
                if abs(Int(t.angularVelocity)) > 50 { return "请保持车身稳定，角速度需在 ±5°/s 以内" }
                if t.encoderM1 != 0 || t.encoderM2 != 0 { return "请先让两轮停稳" }
                return "保持直立、左右水平，松开方向键和摇杆，等待车端就绪"
            }
            return "0327 直立平衡 · 确认后立即出力"
        }
        if clock() < recoveryCooldownUntil { return "等待上次动作冷却" }
        if startBalanceUsesRecovery {
            if !recoveryCapabilityFresh { return "等待车端更新起身许可" }
            if !permitted { return hint }
            if abs(Int(t.angle)) < 600 { return "接近直立 · 车端将平稳接管" }
            return t.angle > 0 ? "前倾 · 车端将向前起身" : "后倾 · 车端将向后起身"
        }
        if !demoMode && sampleNumber < 12 { return "正在识别固件能力" }
        return demoMode ? "演示模式" : "旧版固件仅支持直立启用"
    }

    private func recoveryPermission(_ mode: RecoveryMode) -> Bool {
        guard !isDirect0327, recoveryCapabilityFresh, let telemetry, telemetry.heartbeatValid,
              recoveryReport?.permits(mode) == true, !configDirty, clock() >= recoveryCooldownUntil,
              requestedVector == .zero, lastSentVector == .zero else { return false }
        // Do not duplicate the firmware's limits or infer floor contact.
        return BalanceStart.safeToWait(telemetry) && telemetry.calibrationProgress == 100
    }

    func canRecover(_ mode: RecoveryMode) -> Bool {
        guard !isDirect0327 else { return false }
        if mode == .selfRise { return startBalanceUsesRecovery && canStartBalance }
        return canTune && !recoveryInFlight && recoveryPermission(mode)
    }

    func recover(_ mode: RecoveryMode) {
        guard canRecover(mode), let telemetry else {
            setNotice("车端当前不允许该操作。", error: true)
            return
        }
        clearInputs()
        motionPermit = false
        recoveryOwnedBalance = false
        recoveryStopRequested = false
        currentRecoveryReport = nil
        currentRecoveryDiagnostics = nil
        if mode == .selfRise {
            balanceStart = BalanceStart(token: telemetry.token, configuration: telemetry.config, started: clock())
            setNotice("已确认一次启动，5 秒内等待车端就绪。可随时取消。")
            return
        }
        sendAction(.recover(mode), command: .recover, flag: 0x96, values: [Int16(mode.rawValue)])
    }

    func cancelBalanceStart() {
        guard waitingForBalance else { return }
        balanceStart = nil
        setNotice("等待已取消，未发送起身指令。")
    }

    private func advanceBalanceStart(_ now: TimeInterval) {
        guard let request = balanceStart else { return }
        guard let telemetry, recoveryCapabilityFresh else {
            cancelBalanceStart()
            return
        }
        switch request.evaluate(telemetry, report: recoveryReport, now: now,
                                neutral: neutralReady, recent: recentCommandToken,
                                canContinue: startContextValid && now >= recoveryCooldownUntil) {
        case .wait: return
        case .cancel:
            balanceStart = nil
            let hint = BalanceStart.waitHint(telemetry, permitted: recoveryReport?.permits(.selfRise) == true)
            let reason = now - request.started >= BalanceStart.window ? "启动等待超时 · \(hint)" : "启动条件已变化"
            setNotice("\(reason)，未发送起身指令。", error: true)
        case .send:
            // Consume before enqueue. A failed write is never retried.
            balanceStart = nil
            sendAction(.recover(.selfRise), command: .recover, flag: 0x96,
                       values: [Int16(RecoveryMode.selfRise.rawValue)])
        }
    }

    private func requestRecoveryStop() {
        cancelBalanceStart()
        guard connected, !demoMode, recoveryStopEligible, !recoveryStopRequested else { return }
        disarm()
    }

    private var unconfirmedSafetyWarning: String? {
        guard let action = unconfirmedSafetyStop else { return nil }
        let name = action == .stop ? "急停" : "解除使能"
        return "\(name)未获车端确认，小车仍可能自动出力。请核对实车状态。"
    }

    private func scheduleSafetyDisconnect(enterDemo: Bool = false) {
        // Allow both an in-flight normal write and the queued safety write
        // to drain, plus the next telemetry report. Do not send heartbeats
        // during this bounded wait; autonomous balance is still possible
        // until the controller confirms the stop.
        disconnectDeadline = clock() + 0.65
        demoAfterDisconnect = enterDemo
        requestRecoveryStop()
        requestJogStop()
        if unconfirmedSafetyStop != nil {
            setNotice("等待车端停机回执后断开。小车仍可能自动出力。", error: true)
        }
    }

    var canRecalibrate: Bool {
        guard active, connected, isFresh, neutralReady, pendingAction == nil, disconnectDeadline == nil,
              !recoveryInFlight, directMode != .automaticRecovering, automaticRecoveryWarning == nil,
              let telemetry, telemetry.heartbeatValid else { return false }
        return telemetry.state == .locked || telemetry.state == .fault
    }

    // The controller accepts its last three 100 ms telemetry tokens. The
    // local arrival timestamp excludes both Bluetooth transport delays.
    // Leave headroom for those delays even while the graph is still fresh.
    private var recentCommandToken: Bool {
        guard isFresh, let lastArrival else { return false }
        return (0...0.150).contains(clock() - lastArrival)
    }

    private var neutralReady: Bool {
        let now = clock()
        guard recentCommandToken, let neutralSince, let lastHeartbeat else { return false }
        return now - neutralSince >= 0.15 && now - lastHeartbeat <= 0.125
    }

    var supportsAngleKi: Bool {
        connected && isFresh && configurationProfileKnown &&
            !directGainProfile && telemetry?.supportsAngleKi == true
    }

    var configDirty: Bool {
        guard let telemetry else { return false }
        if telemetry.config.isOfficial && recoveryReport != nil {
            if draftUsesDirect0327 != isDirect0327 { return true }
            if isDirect0327 && !draft.isValidForDirect0327 { return true }
        }
        return draft.forFirmware(supportsAngleKi: telemetry.supportsAngleKi) != telemetry.config
    }

    var commandVector: DriveVector {
        guard canDrive else { return .zero }
        let limit = max(0, min(speedLimit, 1))
        return DriveVector(forward: requestedVector.forward * limit,
                           turn: requestedVector.turn * limit)
    }

    var stateLabel: String {
        guard connected else { return "未连接" }
        guard isFresh, let telemetry else { return "等待遥测" }
        switch telemetry.state {
        case .calibrating: return "静态校准"
        case .locked:
            if directMode == .automaticRecovering { return "等待恢复状态" }
            return directMode == .automaticWaiting && recoveryCapabilityFresh ? "等待自动平衡" : "已锁定"
        case .balancing:
            if directMode == .automaticRecovering { return "平衡中 · 等待恢复确认" }
            if directMode == .automaticBalancing && recoveryCapabilityFresh {
                return automaticDrivePermit ? "自动闭环运行" : "自动闭环 · 驾驶同步中"
            }
            return motionPermit ? "平衡运行" : "平衡中 · 驾驶锁定"
        case .fault: return automaticRecoveryWarning ?? "故障锁定"
        case .linkLost: return "失联原地平衡"
        case .jogging: return "台架点动"
        case .recovering: return "起身控制"
        }
    }

    var linkLabel: String {
        if demoMode { return "本地演示" }
        switch status {
        case .disconnected: return "未连接"
        case .connecting: return "正在连接"
        case .connected: return isFresh ? "遥测正常" : "等待遥测"
        case .failed: return "连接失败"
        }
    }

    var faultLabel: String? {
        guard isFresh, let code = telemetry?.faultCode, code != 0 else { return nil }
        switch code {
        case 1: return "IMU 测量异常"
        case 2: return "控制周期异常"
        case 3: return "欠压或供电异常"
        case 4: return "小车倾倒"
        case 5: return "急停锁定"
        case 6: return "编码器或轮速异常"
        case 7: return "电机输出持续饱和"
        case 8: return "串口接收异常"
        case 9: return "点动引脚检查失败，故障锁定"
        case 10: return "观察点动异常，已锁定"
        default: return "未知故障 (\(code))"
        }
    }

    func refreshEndpoints() {
        guard !demoMode, !connecting else { return }
        link.refreshEndpoints()
        if case .failed = status { return }
        if endpoints.isEmpty {
            setNotice("未发现设备。先在 macOS 系统蓝牙设置中完成配对，再刷新列表。")
        } else if selectedID.isEmpty {
            let modules = endpoints.filter(\.isNativeModule)
            if modules.count == 1 {
                // Preselect only. Opening the radio still requires a click.
                selectedID = modules[0].id
                setNotice("已选中 \(modules[0].name) 的经典蓝牙连接。点击「连接」读取小车状态。")
            }
        }
    }

    func toggleConnection() {
        guard !demoMode, disconnectDeadline == nil else { return }
        if connected || connecting {
            if connected && (jogMayBeActive || recoveryStopEligible || unconfirmedSafetyStop != nil) {
                scheduleSafetyDisconnect()
            } else {
                stopMotion()
                link.disconnect()
            }
        } else if let target = endpoints.first(where: { $0.id == selectedID }) {
            resetSession()
            setNotice("正在连接 \(target.name)…")
            link.connect(target)
        }
    }

    func setDemo(_ enabled: Bool) {
        guard enabled != demoMode, disconnectDeadline == nil else { return }
        if enabled {
            if connected && (jogMayBeActive || recoveryStopEligible || unconfirmedSafetyStop != nil) {
                scheduleSafetyDisconnect(enterDemo: true)
                return
            }
            stopMotion()
            link.disconnect()
            resetSession(clearDraft: true)
            demo = DemoVehicle()
            demoTick = 0
            demoMode = true
            hasPreset = readPreset() != nil
            accept(demo.snapshot())
            setNotice("本地演示已开启。所有操作仅在 Mac 内模拟。")
        } else {
            stopMotion()
            demoMode = false
            resetSession(clearDraft: true)
            hasPreset = readPreset() != nil
            setNotice("已退出演示。选择真实设备后手动连接。")
        }
    }

    func setPage(_ next: RemotePage) {
        guard next != page else { return }
        cancelBalanceStart()
        stopMotion()
        revokeAutomaticDrive()
        page = next
    }

    func setActive(_ next: Bool) {
        active = next
        if !next {
            if queuedAction != nil {
                queuedAction = nil
                pendingAction = nil
                pendingSequence = nil
                setNotice("窗口失去焦点，尚未发送的操作已取消。")
            } else if pendingAction == .arm {
                // The arm command may already have reached the MCU. Do not
                // grant driving permission after focus is restored.
                pendingAction = nil
                pendingSequence = nil
                motionPermit = false
            }
            requestRecoveryStop()
            requestJogStop()
            stopMotion()
            revokeAutomaticDrive()
            heldDirectionKeys.removeAll()
        }
    }

    func setJoystick(_ vector: DriveVector) {
        guard canDrive else {
            suppressJoystickUntilRelease = true
            return
        }
        guard !suppressJoystickUntilRelease else { return }
        keys.removeAll()
        joystick = vector
        updateRequestedVector()
    }

    func releaseJoystick() {
        stopMotion()
        suppressJoystickUntilRelease = false
    }

    @discardableResult
    func handleKey(_ key: UInt16, pressed: Bool, repeatEvent: Bool = false) -> Bool {
        let directions: Set<UInt16> = [13, 0, 1, 2, 126, 123, 125, 124]
        if key == 49, page == .drive {
            // Swallow repetitions too, so Space cannot accidentally activate a focused button.
            if pressed && !repeatEvent { stopMotion() }
            return true
        }
        guard directions.contains(key) else { return false }
        if !pressed {
            heldDirectionKeys.remove(key)
            if keys.remove(key) != nil {
                updateRequestedVector()
                if requestedVector == .zero, lastSentVector != .zero { transmitHeartbeat(immediate: true) }
            }
            return page == .drive
        }
        if page == .drive { heldDirectionKeys.insert(key) }
        guard canDrive else { return false }
        // A key held across a focus change may only generate repeats thereafter.
        guard !repeatEvent else { return true }
        joystick = nil
        keys.insert(key)
        updateRequestedVector()
        return true
    }

    private func clearInputs() {
        keys.removeAll()
        if joystick != nil { suppressJoystickUntilRelease = true }
        joystick = nil
        requestedVector = .zero
    }

    func stopMotion() {
        clearInputs()
        if connected, lastSentVector != .zero {
            transmitHeartbeat(immediate: true)
        }
    }

    func arm() {
        guard allowArmRoute, armAllowed else {
            setNotice("等待姿态、心跳与电源状态满足启用条件。", error: true)
            return
        }
        revokeAutomaticDrive()
        recoveryOwnedBalance = false
        recoveryStopRequested = false
        sendAction(.arm, command: .arm, flag: 0xA5)
    }

    func disarm() {
        autoTakeoverInhibited = true
        revokeAutomaticDrive()
        cancelBalanceStart()
        if recoveryStopEligible {
            recoveryStopRequested = true
            recoveryExpectation?.canceled = true
            recoveryOwnedBalance = false
        }
        if jogMayBeActive { jogStopRequested = true }
        motionPermit = false
        clearInputs()
        sendAction(.disarm, command: .disarm)
    }

    func emergencyStop() {
        autoTakeoverInhibited = true
        revokeAutomaticDrive()
        cancelBalanceStart()
        if recoveryStopEligible {
            recoveryStopRequested = true
            recoveryExpectation?.canceled = true
            recoveryOwnedBalance = false
        }
        if jogMayBeActive { jogStopRequested = true }
        motionPermit = false
        // Put the urgent command ahead of the next periodic zero heartbeat.
        clearInputs()
        sendAction(.stop, command: .emergencyStop)
    }

    func recalibrate() {
        guard canRecalibrate else { return }
        autoTakeoverInhibited = true
        revokeAutomaticDrive()
        motionPermit = false
        clearInputs()
        sendAction(.recalibrate, command: .recalibrate)
    }

    func configurationFromVehicle() {
        if let telemetry { replaceDraft(with: telemetry.config, followingVehicle: true) }
    }

    private var officialGainProfile: Bool {
        !demoMode && (telemetry?.config.isOfficial ?? draft.isOfficial)
    }

    private var directGainProfile: Bool {
        guard officialGainProfile else { return false }
        // Before identification, keep the offline draft's profile but block
        // file and hardware operations until the fresh side frame identifies it.
        return recoveryReport?.isDirect0327 ?? draftUsesDirect0327
    }

    static func gainPresetKey(demoMode: Bool, official: Bool, direct0327: Bool) -> String {
        let base = "balance.config.v1." + (demoMode ? "demo" : "vehicle")
        if !official || demoMode { return base }
        return direct0327 ? base + ".official.direct0327" : base + ".official"
    }

    private var presetKey: String {
        Self.gainPresetKey(demoMode: demoMode, official: officialGainProfile, direct0327: directGainProfile)
    }

    func loadDefaultConfiguration() {
        guard configurationProfileKnown else { return }
        let defaults: BalanceConfig = directGainProfile ? .direct0327 : officialGainProfile ? .official : BalanceConfig()
        replaceDraft(with: defaults, followingVehicle: false)
    }

    private func replaceDraft(with config: BalanceConfig, followingVehicle: Bool, directProfile: Bool? = nil) {
        if let telemetry, config.isOfficial != telemetry.config.isOfficial {
            // Gains cannot be converted safely merely by rescaling their raw values.
            setNotice("增益单位不匹配，请载入当前车端参数。", error: true)
            return
        }
        let direct = config.isOfficial && (directProfile ?? directGainProfile)
        var compatible = telemetry.map { config.forFirmware(supportsAngleKi: $0.supportsAngleKi) } ?? config
        if direct {
            compatible.angleKi = 0
            compatible.directions &= ~UInt8(0x20)
        }
        if draft != compatible { draft = compatible }
        draftUsesDirect0327 = direct
        followingVehicleConfig = followingVehicle
    }

    private func readPreset() -> BalanceConfig? {
        guard configurationProfileKnown,
              let raw = preferences.array(forKey: presetKey) as? [Int],
              (officialGainProfile ? raw.count == 7 : (6...7).contains(raw.count)),
              raw.prefix(5).allSatisfy({ Int16(exactly: $0) != nil }),
              let directions = UInt8(exactly: raw[5]),
              let angleKi = Int16(exactly: raw.count == 7 ? raw[6] : 0) else { return nil }
        // A six-value preset predates angle integration. Preserve its PD
        // behavior instead of introducing the new firmware's default Ki.
        let saved = BalanceConfig(angleKp: Int16(raw[0]), angleKd: Int16(raw[1]),
                                  speedKp: Int16(raw[2]), speedKi: Int16(raw[3]),
                                  zeroAngle: Int16(raw[4]), directions: directions, angleKi: angleKi,
                                  isOfficial: officialGainProfile)
        return (directGainProfile ? saved.isValidForDirect0327 : saved.isValid) ? saved : nil
    }

    func savePreset() {
        guard configurationProfileKnown, draft.isOfficial == officialGainProfile,
              (!draft.isOfficial || draftUsesDirect0327 == directGainProfile),
              directGainProfile ? draft.isValidForDirect0327 : draft.isValid else {
            setNotice("增益档或参数与当前固件不匹配，无法保存预设。", error: true)
            return
        }
        preferences.set(draft.values.map(Int.init) + [Int(draft.directions), Int(draft.angleKi)], forKey: presetKey)
        hasPreset = true
        setNotice("已保存\(demoMode ? "演示" : "实车")预设到本机。写入配置后小车才会采用草稿。")
    }

    func loadPreset() {
        guard let saved = readPreset() else {
            hasPreset = false
            setNotice("没有有效的本机预设。", error: true)
            return
        }
        replaceDraft(with: saved, followingVehicle: false)
        setNotice("本机预设已载入草稿，请核对参数与方向后手动写入配置。")
    }

    func applyConfiguration() {
        guard canTune, draft.isValid, let telemetry else { return }
        guard draft.isOfficial == telemetry.config.isOfficial,
              (!draft.isOfficial || draftUsesDirect0327 == isDirect0327),
              !isDirect0327 || draft.isValidForDirect0327 else {
            setNotice("草稿档位或轴向与车端不一致，请载入车端参数。", error: true)
            return
        }
        let supportsKi = telemetry.supportsAngleKi
        let config = draft.forFirmware(supportsAngleKi: supportsKi)
        let command: BalanceCommand = config.isOfficial ? .configureOfficial : supportsKi ? .configurePID : .configure
        let words = config.isOfficial ? config.officialValues : supportsKi ? config.pidValues : config.values
        sendAction(.configure(config, requiresAngleKi: supportsKi), command: command,
                   flag: config.directions, values: words)
    }

    func jog(wheel: Int, direction: Int, mode confirmedMode: JogMode? = nil) {
        let mode = confirmedMode ?? jogMode
        guard canJog, mode == jogMode, (1...2).contains(wheel),
              direction == 1 || direction == -1 else { return }
        // Clear the previous result before the new operator-authorized attempt.
        lastJogReport = nil
        lastObservationReport = nil
        jogExpectation = nil
        jogStopRequested = false
        sendAction(.jog(wheel, direction, mode), command: mode.command,
                   flag: mode.confirmationFlag, values: [Int16(wheel), Int16(direction)])
    }

    private func linkChanged(_ next: BalanceLink.Status) {
        status = next
        guard !demoMode else { return }
        switch next {
        case .disconnected:
            if lastArrival != nil || telemetry != nil || pendingAction != nil {
                resetSession()
                if let warning = unconfirmedSafetyWarning {
                    setNotice("连接已断开。\(warning)", error: true)
                } else {
                    setNotice("连接已断开。小车会在失联保护中清零驾驶目标。")
                }
            }
        case .connecting:
            resetSession()
        case .connected:
            resetSession()
            if let warning = unconfirmedSafetyWarning {
                setNotice("已打开连接，正在等待固件遥测。\(warning)", error: true)
            } else {
                setNotice("已打开连接，正在等待固件遥测。")
            }
        case .failed(let message):
            resetSession()
            setNotice(unconfirmedSafetyWarning.map { "\(message) \($0)" } ?? message, error: true)
        }
    }

    private func resetSession(clearDraft: Bool = false) {
        let wasOfficial = officialGainProfile
        let wasDirect = directGainProfile
        parser.reset()
        resetJogSession()
        resetRecoverySession()
        clearFaultSamples()
        lastToken = nil
        lastArrival = nil
        sequence = 0
        telemetry = nil
        history.removeAll()
        sampleNumber = 0
        isFresh = false
        pendingAction = nil
        pendingSequence = nil
        queuedAction = nil
        neutralSince = nil
        lastHeartbeat = nil
        motionPermit = false
        autoTakeoverInhibited = unconfirmedSafetyStop != nil
        autoNeutral.reset()
        clearInputs()
        lastSentVector = .zero
        if clearDraft || followingVehicleConfig {
            let oldDefault: BalanceConfig = wasDirect ? .direct0327 : wasOfficial ? .official : BalanceConfig()
            replaceDraft(with: clearDraft ? BalanceConfig() : oldDefault, followingVehicle: true,
                         directProfile: !clearDraft && wasDirect)
        }
        hasPreset = readPreset() != nil
        transportWriteFailed = false
    }

    private func receive(_ bytes: Data) {
        guard !demoMode, status.isConnected else { return }
        for frame in parser.appendFrames(bytes) {
            switch frame {
            case .telemetry(let telemetry): accept(telemetry)
            case .jogReport(let report): acceptJogReport(report)
            case .observationReport(let report): acceptObservationReport(report)
            case .recoveryReport(let report): acceptRecoveryReport(report)
            case .recoveryDiagnostics(let diagnostics): acceptRecoveryDiagnostics(diagnostics)
            case .faultSample(let sample): acceptFaultSample(sample)
            }
        }
    }

    private func clearFaultSamples() {
        if !faultSamples.isEmpty { faultSamples.removeAll() }
    }

    private func acceptFaultSample(_ sample: BalanceFaultSample) {
        // A replay is associated with a live ordinary fault frame, never an
        // independent indication of liveness or a new control permission.
        guard !demoMode, connected, recentCommandToken, let telemetry,
              sample.matches(telemetry),
              !faultSamples.contains(where: { $0.sampleIndex == sample.sampleIndex }) else { return }
        let insertionIndex = faultSamples.firstIndex { $0.sampleIndex > sample.sampleIndex } ?? faultSamples.count
        faultSamples.insert(sample, at: insertionIndex)
    }

    private func acceptJogReport(_ report: BalanceJogReport) {
        guard connected, var expectation = jogExpectation,
              expectation.accept(report, now: clock()) else { return }
        publishJogReports(expectation)
    }

    private func acceptObservationReport(_ report: BalanceObservationReport) {
        guard connected, var expectation = jogExpectation,
              expectation.accept(report, now: clock()) else { return }
        publishJogReports(expectation)
    }

    private func publishJogReports(_ expectation: JogReportExpectation) {
        // Neither event refreshes the watchdog/token or grants a motion permit.
        // The 0x82 report remains hidden until its matching 0x81 pulse is accepted.
        lastJogReport = expectation.pulse
        lastObservationReport = expectation.observation
        jogExpectation = expectation.complete ? nil : expectation
    }

    private func acceptRecoveryReport(_ report: BalanceRecoveryReport) {
        guard !demoMode, connected, isFresh, let telemetry,
              report.nearTelemetryToken(telemetry.token) else { return }
        if report.isDirect0327 && !telemetry.config.isOfficial { return }
        let previousKey = presetKey
        let hadFreshCapability = recoveryCapabilityFresh
        if let previous = recoveryReport {
            let delta = report.token &- previous.token
            if delta == 0 || delta > 32767 { return }
            // A conflicting mode indicator cannot downgrade a known session.
            if previous.isDirect0327 != report.isDirect0327 ||
                (previous.isDirect0327 &&
                 ((previous.directMode == .manual) != (report.directMode == .manual))) {
                recoveryReportArrival = nil
                revokeAutomaticDrive()
                cancelBalanceStart()
                return
            }
        }
        let previousMode = directMode
        recoveryReportArrival = clock()
        recoveryReport = report
        if report.directMode != previousMode &&
            (report.directMode == .automaticBalancing || report.directMode == .automaticRecovering ||
             previousMode == .automaticRecovering) {
            // Both cold capture and recovery discard the old target and
            // heartbeat evidence. New input requires a fresh neutral handshake.
            revokeAutomaticDrive()
            neutralSince = nil
        }
        if telemetry.config.isOfficial && draftUsesDirect0327 != report.isDirect0327 {
            cancelBalanceStart()
            replaceDraft(with: telemetry.config, followingVehicle: true, directProfile: report.isDirect0327)
            setNotice("已识别\(report.isDirect0327 ? "0327 直立" : "官方起身")档，已载入当前车端配置。")
        }
        if previousKey != presetKey || !hadFreshCapability {
            hasPreset = readPreset() != nil
        }
        if !confirmSafetyIfReported(), pendingAction == nil {
            if let warning = unconfirmedSafetyWarning {
                setNotice(warning, error: true)
            } else if let automaticRecoveryWarning {
                setNotice(automaticRecoveryWarning, error: true)
            } else if previousMode == .automaticRecovering && directMode == .automaticSpent, let faultLabel {
                setNotice(faultLabel, error: true)
            }
        }
        synchronizeAutomaticDrive()
        if var expectation = recoveryExpectation,
           expectation.matches(report, currentToken: telemetry.token, now: clock()) {
            expectation.report = report
            recoveryExpectation = expectation
            currentRecoveryReport = report
            resolveRecovery()
        }
    }

    private func acceptRecoveryDiagnostics(_ diagnostics: BalanceRecoveryDiagnostics) {
        // The 0x83 matcher already restricted currentRecoveryReport to the
        // explicitly submitted recovery in this session. Accept the optional
        // follow-up only with that finished report and its new ordinary token.
        // No receive timestamps, permissions or motion state are modified.
        guard !demoMode, connected, recentCommandToken, currentRecoveryDiagnostics == nil,
              let telemetry, let completed = currentRecoveryReport,
              diagnostics.follows(completed, telemetryToken: telemetry.token) else { return }
        currentRecoveryDiagnostics = diagnostics
    }

    private func resolveRecovery() {
        guard let expectation = recoveryExpectation, let report = expectation.report,
              report.result != .none, let telemetry else { return }
        if report.result == .balanceAcquired && expectation.mode == .selfRise && !expectation.canceled {
            guard recentCommandToken, expectation.permitsTakeover(telemetry: telemetry, foreground: active),
                  !configDirty, (0...RecoveryExpectation.responseWindow).contains(clock() - expectation.sentAt)
                  else { return }
            clearInputs()
            lastSentVector = .zero
            motionPermit = true
            recoveryOwnedBalance = true
            setNotice("自主起身成功，车端已进入平衡，驾驶目标为零。")
        } else {
            motionPermit = false
            clearInputs()
            if report.result == .probeLift || report.result == .shortTestComplete {
                setNotice("本次\(expectation.mode.title)结束，请核对现场和车端报告。")
            } else if report.result == .balanceAcquired {
                setNotice("收到车端成功报告，但本地操作已取消，驾驶保持锁定。", error: true)
            } else {
                let angles = String(format: "起始 %+.1f°，最接近直立 %+.1f°",
                                    Double(report.initialAngle) / 100, Double(report.closestAngle) / 100)
                setNotice("\(report.result.label) · \(report.durationMS) ms · \(angles)。未自动重试。", error: true)
            }
        }
        recoveryExpectation = nil
        if case .recover? = pendingAction {
            pendingAction = nil
            pendingSequence = nil
        }
    }

    private func accept(_ frame: BalanceTelemetry) {
        if let lastToken {
            // Unchanged tokens indicate a duplicate packet. A backwards sequence is
            // either old data or a reset, so invalidate the local driving permit.
            let delta = frame.token &- lastToken
            if delta == 0 { return }
            if delta != 1 {
                cancelBalanceStart()
                // No event identifier can disambiguate a fault that ended
                // and recurred in an unseen interval.
                clearFaultSamples()
                // A missing ordinary frame may hide an entire recovery.
                if directMode == .automaticBalancing {
                    revokeAutomaticDrive()
                    neutralSince = nil
                }
            }
            if delta > 32767 {
                // Replayed or out-of-order telemetry cannot refresh liveness.
                // A restarted controller can be rediscovered by reconnecting.
                requestRecoveryStop()
                motionPermit = false
                clearInputs()
                isFresh = false
                resetJogSession()
                resetRecoverySession()
                pendingAction = nil
                pendingSequence = nil
                queuedAction = nil
                neutralSince = nil
                lastHeartbeat = nil
                setNotice("遥测序号回退，驾驶已锁定。请断开后重新连接。", error: true)
                return
            }
        } else {
            sequence = frame.sequence &+ 1
        }
        if !demoMode && !isFresh && frame.faultCode == 0 {
            if let warning = unconfirmedSafetyWarning {
                setNotice(warning, error: true)
            } else if frame.batteryMV < 5_000 && !frame.canArm && !frame.canJog {
                setNotice("已收到实车遥测。动力电压过低，电机已锁定。仅接 USB 时，VM 读数不代表电池电压。")
            } else {
                setNotice("已收到实车遥测。")
            }
        }
        if waitingForBalance && !BalanceStart.safeToWait(frame) { cancelBalanceStart() }
        let previousProfile = officialGainProfile
        if !isFresh || frame.state != .fault || telemetry?.state != .fault ||
            telemetry?.faultCode != frame.faultCode {
            clearFaultSamples()
        }
        if directMode == .automaticBalancing &&
            (frame.state != .balancing || telemetry?.state != .balancing) {
            revokeAutomaticDrive()
            neutralSince = nil
        }
        lastToken = frame.token
        lastArrival = clock()
        isFresh = true
        telemetry = frame
        if !frame.supportsJogMode(jogMode) { jogMode = .normal }
        sampleNumber += 1
        history.append(AnglePoint(id: sampleNumber, degrees: Double(frame.angle) / 100))
        if history.count > 150 { history.removeFirst(history.count - 150) }

        // Preserve edited drafts only while the firmware uses the same gain units.
        if draft.isOfficial != frame.config.isOfficial {
            replaceDraft(with: frame.config, followingVehicle: true)
            setNotice("已载入车端\(frame.config.isOfficial ? "0327 官方" : "旧版")增益单位，异档草稿不会发送。")
        } else if followingVehicleConfig && draft != frame.config {
            replaceDraft(with: frame.config, followingVehicle: true)
        } else if !frame.supportsAngleKi && draft.angleKi != 0 {
            // A saved new-board draft may follow a user onto an old board.
            // Retain its legacy fields while explicitly disabling unsupported Ki.
            replaceDraft(with: draft, followingVehicle: followingVehicleConfig)
        }
        if sampleNumber == 1 || previousProfile != officialGainProfile { hasPreset = readPreset() != nil }
        let confirmedSafety = confirmSafetyIfReported()
        if let action = pendingAction, let pendingSequence, confirms(action, frame, pendingSequence) {
            if action == .arm && active && frame.heartbeatValid && directMode?.allowsManualArm != false {
                motionPermit = true
            }
            if case .configure = action { replaceDraft(with: frame.config, followingVehicle: true) }
            pendingAction = nil
            self.pendingSequence = nil
            if action == .arm {
                setNotice(motionPermit ? "已启用平衡。可使用摇杆或方向键驾驶。" :
                    "车端已经平衡，驾驶仍锁定。请扶稳小车，解除使能后重新启用。")
            } else {
                setNotice(confirmationText(action))
            }
        }
        if frame.state != .balancing || !frame.heartbeatValid {
            if automaticDrivePermit || directMode == .automaticBalancing {
                revokeAutomaticDrive()
                neutralSince = nil
            }
            clearInputs()
            motionPermit = false
        }
        if frame.state == .fault, let faultLabel {
            recoveryExpectation?.canceled = true
            recoveryOwnedBalance = false
            if let warning = unconfirmedSafetyWarning, !demoMode {
                setNotice(warning, error: true)
            } else if !confirmedSafety && (pendingAction != .disarm || automaticRecoveryWarning != nil) {
                setNotice(automaticRecoveryWarning ?? faultLabel, error: true)
            }
            if pendingAction != .stop && pendingAction != .recalibrate && pendingAction != .disarm {
                pendingAction = nil
                pendingSequence = nil
                queuedAction = nil
            }
        }
        if frame.state == .locked || frame.state == .fault {
            recoveryOwnedBalance = false
        }
        resolveRecovery()
        synchronizeAutomaticDrive()
    }

    @discardableResult
    private func confirmSafetyIfReported() -> Bool {
        guard !demoMode, connected, recentCommandToken, let action = unconfirmedSafetyStop,
              let frame = telemetry, confirms(action, frame, pendingSequence ?? 0) else { return false }
        unconfirmedSafetyStop = nil
        if pendingAction == action {
            pendingAction = nil
            pendingSequence = nil
        }
        setNotice(confirmationText(action))
        return true
    }

    private func confirms(_ action: RemoteAction, _ frame: BalanceTelemetry, _ sent: UInt8) -> Bool {
        // Emergency/lock commands intentionally remain effective with stale tokens.
        if action == .stop {
            return frame.state == .fault && frame.faultCode == 5 && frame.pwmM1 == 0 && frame.pwmM2 == 0
        }
        if action == .disarm {
            // Recovery already reports zero PWM before disarm. Wait for
            // the mode-2 acknowledgement that cancels automatic output.
            if frame.config.isOfficial && recoveryReport == nil { return false }
            if let directMode, directMode != .manual {
                guard directMode == .automaticSpent && recoveryCapabilityFresh else { return false }
            }
            return [.locked, .fault, .calibrating].contains(frame.state) &&
                frame.pwmM1 == 0 && frame.pwmM2 == 0
        }
        guard frame.sequence &- sent < 128 else { return false }
        switch action {
        case .arm: return frame.state == .balancing && frame.heartbeatValid
        case .recalibrate: return frame.state == .calibrating
        case .configure(let config, let requiresAngleKi):
            return frame.supportsAngleKi == requiresAngleKi && frame.config == config
        case .jog(let wheel, let direction, let mode):
            return frame.matchesJogRequest(wheel: wheel, direction: direction, mode: mode)
        case .recover, .disarm, .stop: return false
        }
    }

    private func confirmationText(_ action: RemoteAction) -> String {
        switch action {
        case .arm: return "平衡已启用。"
        case .disarm:
            return directMode == .automaticSpent ? "自动恢复已取消，车端回报两路目标 PWM 已归零。" :
                "车端回报两路目标 PWM 已归零。"
        case .stop: return "小车报告急停锁定。"
        case .recalibrate: return "开始校准，请保持小车静止。"
        case .configure: return "参数回读一致。配置仅保存在本次上电会话。"
        case .recover: return "起身指令完成。"
        case .jog(let wheel, _, let mode):
            return demoMode ? "M\(wheel) 模拟点动，未控制实车。" :
                "M\(wheel) 点动指令已收到回执。目标 PWM 为 \(mode.permille / 10)%，轮子是否转动需目视确认。"
        }
    }

    private func sendAction(_ action: RemoteAction, command: BalanceCommand,
                            flag: UInt8 = 0, values: [Int16] = []) {
        guard connected else {
            setNotice("连接未打开。", error: true)
            return
        }
        // An emergency stop supersedes any outstanding action. Lock cannot
        // supersede an emergency stop already being transmitted.
        guard pendingAction == nil || action == .stop ||
                (action == .disarm && pendingAction != .stop) else { return }
        pendingAction = action
        pendingSequence = nil
        actionStarted = clock()
        let planned = QueuedAction(action: action, command: command, flag: flag, values: values,
                                   armRoute: balanceStartRoute, directProfile: isDirect0327)
        if action == .disarm || action == .stop {
            if !demoMode { unconfirmedSafetyStop = action }
            queuedAction = nil
            transmitAction(planned)
        } else {
            // Use the next 50 ms slot for this single action, leaving the
            // preceding UART write time to drain. The next slot resumes the
            // neutral heartbeat; no arm/jog/configuration retries are queued.
            queuedAction = planned
            setNotice("等待发送指令…")
        }
    }

    private func transmitAction(_ planned: QueuedAction) {
        if case .recover = planned.action, let previous = recoveryReport,
           previous.mode != 0, previous.sequence == sequence {
            // The MCU retains old results; never reuse the retained command's
            // sequence for a fresh recovery attempt, even after u8 wraparound.
            sequence &+= 1
        }
        let sentSequence = sequence
        if send(planned.command, flag: planned.flag, values: planned.values) {
            pendingSequence = sentSequence
            if case .recover(let mode) = planned.action, let telemetry {
                recoveryExpectation = RecoveryExpectation(sequence: sentSequence, mode: mode,
                    sentToken: telemetry.token, sentAt: clock())
                recoveryCooldownUntil = clock() + 5
            }
            if case .jog(let wheel, let direction, let mode) = planned.action,
               let config = telemetry?.config,
               let target = mode.target(wheel: wheel, direction: direction, config: config) {
                jogExpectation = JogReportExpectation(sequence: sentSequence, wheel: wheel,
                                                       target: target, sentAt: clock(), mode: mode)
                if mode != .normal { jogCooldownUntil = clock() + mode.cooldown }
            }
            setNotice(planned.action.waitingText + "…")
        } else {
            pendingAction = nil
            pendingSequence = nil
            motionPermit = false
            if connected {
                if case .jog = planned.action {
                    setNotice("点动指令发送未确认，检查链路和小车状态，未自动重试。", error: true)
                } else if case .recover = planned.action {
                    setNotice("起身指令发送未确认，检查链路和现场。未自动重试。", error: true)
                } else {
                    setNotice("指令未发出，请检查连接并重试。", error: true)
                }
            }
        }
    }

    private func actionStillAllowed(_ planned: QueuedAction) -> Bool {
        guard active, connected, isFresh, neutralReady,
              let telemetry, telemetry.heartbeatValid else { return false }
        switch planned.action {
        case .arm:
            return planned.armRoute == balanceStartRoute && allowArmRoute && !configDirty && requestedVector == .zero && lastSentVector == .zero &&
                [BalanceState.locked, .linkLost].contains(telemetry.state) && telemetry.canArm
        case .configure(let config, let requiresAngleKi):
            return directMode?.allowsManualArm != false && configurationProfileKnown && planned.directProfile == isDirect0327 &&
                telemetry.state == .locked && telemetry.supportsAngleKi == requiresAngleKi && config.isOfficial == telemetry.config.isOfficial &&
                (!config.isOfficial || draftUsesDirect0327 == isDirect0327) &&
                (!isDirect0327 || config.isValidForDirect0327)
        case .recalibrate:
            return directMode != .automaticRecovering && automaticRecoveryWarning == nil &&
                [.locked, .fault].contains(telemetry.state)
        case .recover(let mode):
            return !demoMode && telemetry.state == .locked && !recoveryInFlight && recoveryPermission(mode)
        case .jog(_, _, let mode):
            return directMode?.allowsManualArm != false && !configDirty && telemetry.state == .locked && telemetry.canJog &&
                mode == jogMode && clock() >= jogCooldownUntil &&
                telemetry.supportsJogMode(mode)
        case .disarm, .stop: return true
        }
    }

    private func updateRequestedVector() {
        if let joystick {
            requestedVector = joystick
            return
        }
        let forward = keys.contains(13) || keys.contains(126) ? 1.0 : 0
        let backward = keys.contains(1) || keys.contains(125) ? 1.0 : 0
        let left = keys.contains(0) || keys.contains(123) ? 1.0 : 0
        let right = keys.contains(2) || keys.contains(124) ? 1.0 : 0
        requestedVector = DriveVector(forward: forward - backward, turn: right - left)
    }

    private func transmitHeartbeat(immediate: Bool = false) {
        guard connected, telemetry != nil, disconnectDeadline == nil,
              !(jogStopRequested && jogMayBeActive),
              !(recoveryStopRequested && (recoveryInFlight || telemetry?.state == .balancing)) else { return }
        if !recentCommandToken {
            // Stop periodic retransmission on a delayed link. If we were
            // moving, still attempt a final neutral frame. Disarm and
            // emergency stop use their own path and never wait for a token.
            clearInputs()
            neutralSince = nil
            revokeAutomaticDrive()
            guard lastSentVector != .zero else { return }
            motionPermit = false
        }
        let vector = jogMayBeActive || recoveryInFlight ? DriveVector.zero : commandVector
        let now = clock()
        let sentSequence = sequence
        if send(.drive, values: vector.wireValues) {
            if lastSentVector != vector { lastSentVector = vector }
            if vector == .zero {
                if neutralSince == nil || lastHeartbeat.map({ now - $0 > 0.125 }) != false {
                    neutralSince = now
                }
                if !demoMode, active, let telemetry,
                   directMode == .automaticBalancing && telemetry.state == .balancing {
                    autoNeutral.record(sequence: sentSequence, token: telemetry.token, now: now)
                }
            } else {
                neutralSince = nil
                autoNeutral.reset()
            }
            lastHeartbeat = now
            transportWriteFailed = false
        } else if !immediate && connected && pendingAction != .stop && pendingAction != .disarm {
            // The nonblocking link may skip a normal frame when its previous
            // write has not yet drained. Drop motion instead of stacking it.
            if vector != .zero || lastSentVector != .zero ||
                lastHeartbeat.map({ now - $0 > 0.15 }) == true {
                motionPermit = false
                revokeAutomaticDrive()
                clearInputs()
                if !transportWriteFailed {
                    setNotice("发送受阻，已清零驾驶目标。请扶稳小车，解除使能后重新启用。", error: true)
                    transportWriteFailed = true
                }
            }
        }
    }

    @discardableResult
    private func send(_ command: BalanceCommand, flag: UInt8 = 0,
                      values: [Int16] = []) -> Bool {
        let token = telemetry?.token ?? 0
        let currentSequence = sequence
        if demoMode {
            demo.receive(command, sequence: currentSequence, flag: flag, values: values)
        } else {
            guard status.isConnected, link.send(BalanceWire.command(command, sequence: sequence,
                                                token: token, flag: flag, values: values)) else {
                return false
            }
        }
        sequence &+= 1
        return true
    }

    // Internal to make deterministic ticks available to the local simulator tests.
    func tick() {
        let now = clock()
        if let deadline = disconnectDeadline {
            if now >= deadline || !status.isConnected || unconfirmedSafetyStop == nil {
                let enterDemo = demoAfterDisconnect
                let warning = unconfirmedSafetyWarning
                disconnectDeadline = nil
                demoAfterDisconnect = false
                if status.isConnected { link.disconnect() }
                if enterDemo { setDemo(true) }
                if let warning {
                    setNotice("连接已断开。\(warning)", error: true)
                } else if !enterDemo {
                    setNotice("车端已确认停机，连接已断开。")
                }
            }
            return
        }
        if !demoMode, isFresh, let lastArrival, now - lastArrival > 0.45 {
            requestRecoveryStop()
            recoveryExpectation?.canceled = true
            isFresh = false
            clearFaultSamples()
            jogMode = .normal
            motionPermit = false
            revokeAutomaticDrive()
            clearInputs()
            lastSentVector = .zero
            pendingAction = nil
            pendingSequence = nil
            queuedAction = nil
            neutralSince = nil
            lastHeartbeat = nil
            let automatic = directMode == .automaticBalancing || directMode == .automaticRecovering
            setNotice(unconfirmedSafetyWarning ??
                (automatic ? "遥测超过 450 ms 未更新，驾驶目标已清零。小车仍可能自行出力，驾驶需重新回中同步。" :
                    "遥测超过 450 ms 未更新。本地驾驶目标已清零，恢复后需重新启用。"), error: true)
        }
        if let expectation = jogExpectation, now - expectation.sentAt > JogReportExpectation.responseWindow {
            jogExpectation = nil
        }
        if let expectation = recoveryExpectation, now - expectation.sentAt > RecoveryExpectation.responseWindow {
            requestRecoveryStop()
            recoveryExpectation = nil
            motionPermit = false
            if case .recover? = pendingAction {
                pendingAction = nil
                pendingSequence = nil
            }
            setNotice("起身回执超时，驾驶保持锁定。未自动重试。", error: true)
        }
        let actionTimeout: TimeInterval
        if case .recover? = pendingAction {
            actionTimeout = RecoveryExpectation.responseWindow
        } else if case .jog(_, _, .observation)? = pendingAction {
            actionTimeout = JogReportExpectation.responseWindow
        } else {
            actionTimeout = 1.3
        }
        if let pendingAction, now - actionStarted > actionTimeout {
            self.pendingAction = nil
            pendingSequence = nil
            queuedAction = nil
            if case .jog = pendingAction {
                if lastJogReport != nil {
                    setNotice("本次点动已收到诊断报告，实时 PWM 回执未捕获。")
                } else {
                    setNotice("点动结果未确认，请检查小车实际状态。未自动重试。", error: true)
                }
            } else if case .recover = pendingAction {
                setNotice("起身回执超时，未自动重试。", error: true)
            } else {
                setNotice(unconfirmedSafetyWarning ??
                    "\(pendingAction.waitingText)超时，请核对小车状态后重试。", error: true)
            }
        }
        advanceBalanceStart(now)
        synchronizeAutomaticDrive()
        if let action = queuedAction {
            queuedAction = nil
            if actionStillAllowed(action) {
                transmitAction(action)
            } else {
                pendingAction = nil
                pendingSequence = nil
                setNotice("车端状态已变化，未发送指令。", error: true)
                transmitHeartbeat()
            }
        } else if connected {
            transmitHeartbeat()
        }
        if demoMode {
            demo.advance()
            if let report = demo.takeJogReport() { acceptJogReport(report) }
            if let report = demo.takeObservationReport() { acceptObservationReport(report) }
            demoTick += 1
            if demoTick % 2 == 0 { accept(demo.snapshot()) }
        }
    }

    private func setNotice(_ message: String, error: Bool = false) {
        notice = message
        noticeIsError = error
    }
}

// The demo engine has no reference to Bluetooth or serial transport.
private struct DemoVehicle {
    var sequence: UInt8 = 0
    var token: UInt16 = 0
    var state = BalanceState.locked
    var fault: UInt8 = 0
    var config = BalanceConfig()
    var progress: UInt8 = 100
    var command = DriveVector.zero
    var angle = 0.0
    var angularVelocity = 0.0
    var wheels = [0.0, 0.0]
    var pwm = [0.0, 0.0]
    var jogTicks = 0
    var jogCooldown = 0
    var activeJog: (sequence: UInt8, wheel: UInt8, target: Int16, mode: JogMode)?
    var jogReport: BalanceJogReport?
    var observationReport: BalanceObservationReport?
    var jogHeartbeatTicks = 0
    var calibrationTicks = 0
    var neutralTicks = 0
    var heartbeat = false

    mutating func receive(_ kind: BalanceCommand, sequence: UInt8,
                          flag: UInt8, values: [Int16]) {
        self.sequence = sequence
        switch kind {
        case .drive:
            heartbeat = true
            jogHeartbeatTicks = 0
            guard values.count >= 2 else { return }
            if values[0] != 0 || values[1] != 0 { neutralTicks = 0 }
            guard state == .balancing else { command = .zero; return }
            command = DriveVector(forward: Double(values[0]) / 1000, turn: Double(values[1]) / 1000)
        case .arm:
            if state == .locked && flag == 0xA5 { state = .balancing }
        case .disarm:
            finishJog(normal: false)
            if fault == 0 { state = .locked }
            command = .zero
            heartbeat = false
            neutralTicks = 0
        case .emergencyStop:
            finishJog(normal: false)
            state = .fault
            fault = 5
            command = .zero
            heartbeat = false
            neutralTicks = 0
        case .recalibrate:
            state = .calibrating
            calibrationTicks = 0
            progress = 0
            fault = 0
        case .configure, .configurePID:
            guard state == .locked,
                  let proposed = BalanceWire.configuration(kind, flag: flag, values: values) else { return }
            if config.directions != proposed.directions {
                state = .calibrating
                calibrationTicks = 0
                progress = 0
            }
            config = proposed
        case .configureOfficial:
            break // The local simulator deliberately keeps its legacy gain units.
        case .recover:
            break // The simulator never advertises or performs real recovery.
        case .jog, .startJog, .observeJog:
            guard let mode = JogMode(command: kind), state == .locked, flag == mode.confirmationFlag, values.count >= 2, jogCooldown == 0,
                  let target = mode.target(wheel: Int(values[0]), direction: Int(values[1]), config: config) else { return }
            state = .jogging
            jogTicks = mode.durationMS / 50
            jogCooldown = Int(mode.cooldown * 20) + 1
            let wheel = Int(values[0]) - 1
            pwm[wheel] = Double(target)
            wheels[wheel] = Double(values[1]) * 3
            activeJog = (sequence, UInt8(values[0]), target, mode)
        }
    }

    mutating func finishJog(normal: Bool) {
        guard let active = activeJog else { return }
        let elapsed = normal ? active.mode.durationMS : max(0, active.mode.durationMS - max(0, jogTicks + 1) * 50)
        let cycles = UInt16(elapsed / 5)
        let raw = (0..<2).map { index -> Int16 in
            let sign = config.directions & (1 << (index + 2)) != 0 ? -1 : 1
            return Int16(Int(wheels[index]) * (elapsed / 40) * sign)
        }
        jogReport = BalanceJogReport(sequence: active.sequence, wheel: active.wheel, target: active.target,
                                     durationMS: UInt16(elapsed), rawM1: raw[0],
                                     rawM2: raw[1], checkedCycles: cycles,
                                     outputCycles: cycles, minimumVM: 11840, statusBits: normal ? 3 : 1)
        if active.mode == .observation {
            let net = Int(raw[Int(active.wheel) - 1])
            let edges = abs(net)
            observationReport = BalanceObservationReport(
                sequence: active.sequence, wheel: active.wheel,
                aEdges: UInt16((edges + 1) / 2), bEdges: UInt16(edges / 2),
                forwardTransitions: UInt16(max(0, net)), reverseTransitions: UInt16(max(0, -net)),
                invalidTransitions: 0, durationMS: UInt16(elapsed), statesMask: edges >= 4 ? 15 : 1)
        }
        activeJog = nil
        pwm = [0, 0]
        wheels = [0, 0]
    }

    mutating func takeJogReport() -> BalanceJogReport? {
        defer { jogReport = nil }
        return jogReport
    }

    mutating func takeObservationReport() -> BalanceObservationReport? {
        defer { observationReport = nil }
        return observationReport
    }

    mutating func advance() {
        jogHeartbeatTicks += 1
        if heartbeat && command == .zero { neutralTicks = min(neutralTicks + 1, 5) }
        if jogCooldown > 0 { jogCooldown -= 1 }
        if state == .calibrating {
            calibrationTicks += 1
            progress = UInt8(min(100, calibrationTicks * 5))
            if progress == 100 { state = .locked }
        }
        if state == .jogging {
            if activeJog?.mode == .observation && jogHeartbeatTicks >= 3 {
                finishJog(normal: false)
                state = .locked
                return
            }
            // Keep one 100 ms telemetry sample observable before the next state.
            jogTicks -= 1
            if jogTicks < 0 {
                finishJog(normal: true)
                state = .locked
            }
            return
        }
        let running = state == .balancing
        let priorAngle = angle
        let targetAngle = running ? command.forward * 7 : 0
        angle += (targetAngle - angle) * 0.32
        angularVelocity = (angle - priorAngle) / 0.05
        let left = running ? command.forward + command.turn : 0
        let right = running ? command.forward - command.turn : 0
        let targets = config.directions & 0x40 != 0 ? [left, right] : [right, left]
        for index in 0..<2 {
            wheels[index] += (max(-1, min(1, targets[index])) * 46 - wheels[index]) * 0.23
            let motorSign = config.directions & (1 << index) != 0 ? -1.0 : 1.0
            pwm[index] = running ? max(-700, min(700, targets[index] * 560)) * motorSign : 0
        }
    }

    mutating func snapshot() -> BalanceTelemetry {
        token &+= 1
        let ready = heartbeat && neutralTicks >= 3 && state == .locked
        let kiFlag = UInt8(config.angleKi / 2 + 1) << 5
        let flags: UInt8 = kiFlag | 0x18 | (heartbeat ? 4 : 0) | (ready ? 1 : 0) | (ready && jogCooldown == 0 ? 2 : 0)
        return BalanceTelemetry(sequence: sequence, token: token, state: state, faultCode: fault,
                                batteryMV: 11840, angle: Int16(angle * 100),
                                angularVelocity: Int16(angularVelocity * 10),
                                encoderM1: Int16(wheels[0]), encoderM2: Int16(wheels[1]),
                                pwmM1: Int16(pwm[0]), pwmM2: Int16(pwm[1]), config: config,
                                calibrationProgress: progress,
                                flags: flags,
                                droppedFrames: 0)
    }
}
