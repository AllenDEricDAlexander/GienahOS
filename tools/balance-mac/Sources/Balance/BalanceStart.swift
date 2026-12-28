import Foundation

/// An explicit, bounded request from the current user session. The MCU is
/// the sole source of posture and motion eligibility. In particular no Mac
/// angle range can restrict this to a previous test's resting angle.
struct BalanceStart {
    enum Decision: Equatable { case wait, send, cancel }
    enum Route: Equatable { case identifying, legacyArm, recovery, direct0327Arm, direct0327Automatic }

    static func route(telemetry: BalanceTelemetry?, hasRecoveryReport: Bool,
                      demoMode: Bool, sampleCount: Int, isDirect0327: Bool = false,
                      directMode: DirectBalanceMode? = nil) -> Route {
        // linkLost already belongs to the balancing controller and uses the
        // existing reacquisition path. The demo deliberately remains legacy.
        if demoMode { return .legacyArm }
        if let directMode {
            return directMode.allowsManualArm ? .direct0327Arm : .direct0327Automatic
        }
        if isDirect0327 { return .direct0327Arm }
        if telemetry?.state == .linkLost { return .legacyArm }
        // The official gain marker is also positive evidence of recovery
        // firmware, even before its separate 0x83 capability report arrives.
        if telemetry?.config.isOfficial == true || hasRecoveryReport { return .recovery }
        return sampleCount >= 12 ? .legacyArm : .identifying
    }

    static func directArmReady(_ telemetry: BalanceTelemetry, capabilityFresh: Bool) -> Bool {
        capabilityFresh && telemetry.config.isValidForDirect0327 &&
            (telemetry.state == .locked || telemetry.state == .linkLost) && telemetry.faultCode == 0 &&
            telemetry.canArm && telemetry.heartbeatValid && telemetry.calibrationProgress == 100 &&
            (telemetry.state == .linkLost || (telemetry.pwmM1 == 0 && telemetry.pwmM2 == 0)) &&
            (10200...13350).contains(Int(telemetry.batteryMV))
    }

    static func automaticDriveHealthy(_ telemetry: BalanceTelemetry, report: BalanceRecoveryReport?,
                                      capabilityFresh: Bool, configMatches: Bool) -> Bool {
        capabilityFresh && configMatches && report?.directMode == .automaticBalancing &&
            report?.nearTelemetryToken(telemetry.token) == true &&
            telemetry.config.isValidForDirect0327 && telemetry.state == .balancing &&
            telemetry.faultCode == 0 && telemetry.heartbeatValid &&
            (9500...13350).contains(Int(telemetry.batteryMV))
    }

    static let window: TimeInterval = 5
    let token: UInt16
    let configuration: BalanceConfig
    let started: TimeInterval

    static func safeToWait(_ t: BalanceTelemetry) -> Bool {
        (t.state == .calibrating || t.state == .locked) && t.faultCode == 0 &&
        (10500...12900).contains(Int(t.batteryMV)) && t.pwmM1 == 0 && t.pwmM2 == 0
    }

    /// Hints explain the latest observation. Only the paired MCU report
    /// decides whether the car may move.
    static func waitHint(_ t: BalanceTelemetry, permitted: Bool) -> String {
        if !(10500...12900).contains(Int(t.batteryMV)) {
            return String(format: "动力电压 %.2f V，需 10.5–12.9 V", Double(t.batteryMV) / 1000)
        }
        if t.state == .calibrating { return "静态校准 \(t.calibrationProgress)%" }
        if !t.heartbeatValid { return "等待车端确认蓝牙心跳" }
        if permitted { return "等待新的配对回执" }
        if abs(Int(t.angle)) > 4000 {
            return String(format: "当前倾角 %+.1f°，超出 ±40°", Double(t.angle) / 100)
        }
        if t.encoderM1 != 0 || t.encoderM2 != 0 { return "等待两轮停止" }
        if abs(Int(t.angularVelocity)) > 40 { return "等待车身停止晃动" }
        return "等待车端确认姿态与静止状态"
    }

    func evaluate(_ t: BalanceTelemetry, report: BalanceRecoveryReport?,
                  now: TimeInterval, neutral: Bool, recent: Bool, canContinue: Bool) -> Decision {
        guard canContinue, Self.safeToWait(t), t.config == configuration,
              (0..<Self.window).contains(now - started), t.token &- token < 32768 else { return .cancel }
        // A report received before confirmation cannot trigger a command.
        // A newer report must match the ordinary frame, including at wrap.
        guard t.state == .locked, t.calibrationProgress == 100, t.heartbeatValid,
              neutral, recent, let report, !report.isDirect0327, report.token == t.token,
              (1...32767).contains(report.token &- token),
              report.stage == .idle || report.stage == .finished,
              report.permits(.selfRise) else { return .wait }
        return .send
    }
}

extension RecoveryResult {
    var label: String {
        switch self {
        case .none: return "等待结果"
        case .probeLift: return "试探有抬起"
        case .balanceAcquired: return "车端报告已接管平衡"
        case .shortTestComplete: return "短测结束"
        case .noLift: return "无明显抬起"
        case .wrongDirection: return "角度反向或回落"
        case .wheelFeedback: return "轮速或反馈异常"
        case .postureLimit: return "姿态越界"
        case .power: return "供电异常"
        case .canceled: return "心跳中断或取消"
        case .timeout: return "超时"
        case .protection: return "系统保护"
        case .probeNoLift: return "试探无明显抬起"
        case .motorOutput: return "输出引脚异常"
        }
    }
}

/// Qualifies automatic driving takeover using locally emitted zero heartbeats
/// and a subsequent ordinary telemetry acknowledgement.
struct AutoNeutralSync {
    private struct Sent {
        let sequence: UInt8
        let token: UInt16
        let time: TimeInterval
    }
    private var acknowledgedSince: TimeInterval?
    private var lastAcknowledged: TimeInterval?
    private var sent: [Sent] = []

    mutating func reset() {
        acknowledgedSince = nil
        lastAcknowledged = nil
        sent.removeAll(keepingCapacity: true)
    }

    mutating func record(sequence: UInt8, token: UInt16, now: TimeInterval) {
        if sent.last.map({ !(0...0.125).contains(now - $0.time) }) != false { reset() }
        sent.removeAll { now - $0.time > 0.35 }
        sent.append(Sent(sequence: sequence, token: token, time: now))
    }

    mutating func confirmed(by telemetry: BalanceTelemetry, now: TimeInterval) -> Bool {
        guard let last = sent.last, (0...0.125).contains(now - last.time),
              telemetry.heartbeatValid,
              let ack = sent.last(where: {
                  telemetry.sequence == $0.sequence && (1...3).contains(telemetry.token &- $0.token) &&
                      (0...0.35).contains(now - $0.time)
              }) else { return false }
        if let lastAcknowledged, ack.time < lastAcknowledged { return false }
        if ack.time != lastAcknowledged {
            if lastAcknowledged.map({ !(0...0.125).contains(ack.time - $0) }) != false {
                acknowledgedSince = ack.time
            }
            lastAcknowledged = ack.time
        }
        return acknowledgedSince.map { ack.time - $0 >= 0.15 } == true
    }
}
