import Foundation

enum BalanceCommand: UInt8 {
    case drive = 1
    case arm = 2
    case disarm = 3
    case emergencyStop = 4
    case recalibrate = 5
    case configure = 6
    case jog = 7
    case startJog = 8
    case observeJog = 9
    case configurePID = 10
    case recover = 11
    case configureOfficial = 12
}

enum RecoveryMode: UInt8, CaseIterable, Hashable {
    case probe = 1
    case selfRise = 2
    case shortBalanceTest = 3

    var title: String {
        switch self {
        case .probe: return "起身试探"
        case .selfRise: return "自主起身"
        case .shortBalanceTest: return "原地短测"
        }
    }
}

enum RecoveryStage: UInt8 {
    case idle = 0
    case lifting = 1
    case approaching = 2
    case stabilizing = 3
    case finished = 4
}

enum RecoveryResult: UInt8 {
    case none = 0
    case probeLift = 1
    case balanceAcquired = 2
    case shortTestComplete = 3
    case noLift = 4
    case wrongDirection = 5
    case wheelFeedback = 6
    case postureLimit = 7
    case power = 8
    case canceled = 9
    case timeout = 10
    case protection = 11
    case probeNoLift = 12
    case motorOutput = 13
}

enum JogMode: CaseIterable, Hashable {
    case normal, startTest, observation

    var command: BalanceCommand {
        switch self {
        case .normal: return .jog
        case .startTest: return .startJog
        case .observation: return .observeJog
        }
    }
    init?(command: BalanceCommand) {
        guard let mode = Self.allCases.first(where: { $0.command == command }) else { return nil }
        self = mode
    }
    var confirmationFlag: UInt8 {
        switch self {
        case .normal: return 0xa5
        case .startTest: return 0x5a
        case .observation: return 0xc3
        }
    }
    var title: String {
        switch self {
        case .normal: return "普通点动"
        case .startTest: return "起转测试"
        case .observation: return "观察点动"
        }
    }
    var permille: Int16 { self == .normal ? 120 : 240 }
    var durationMS: Int {
        switch self {
        case .normal: return 100
        case .startTest: return 150
        case .observation: return 3000
        }
    }
    var cooldown: TimeInterval {
        switch self {
        case .normal: return 1
        case .startTest: return 2
        case .observation: return 6
        }
    }

    func target(wheel: Int, direction: Int, config: BalanceConfig) -> Int16? {
        guard (1...2).contains(wheel), direction == 1 || direction == -1 else { return nil }
        let reverse = config.directions & (1 << (wheel - 1)) != 0
        return Int16(direction * (reverse ? -Int(permille) : Int(permille)))
    }
}

struct BalanceConfig: Equatable {
    var angleKp: Int16 = 65
    var angleKd: Int16 = 350
    var speedKp: Int16 = 5
    var speedKi: Int16 = 30
    var zeroAngle: Int16 = 0
    var directions: UInt8 = 0x4b
    var angleKi: Int16 = 4
    /// True for the gain units of the official 0327 angle PD / speed PI profile.
    var isOfficial = false

    static let official = BalanceConfig(angleKp: 1913, angleKd: 210, speedKp: 700, speedKi: 100,
                                       zeroAngle: 0, directions: 0x4b, angleKi: 0, isOfficial: true)
    /// The direct-upright YB-BST01 target uses the 200 Hz SmoothLoop defaults
    /// (Kp 191.3, Kd 0.185, Vp 5.80, Vi 0.095), with the original
    /// X-axis and wheel/encoder orientation (0x08).
    static let direct0327 = BalanceConfig(angleKp: 1913, angleKd: 185, speedKp: 580, speedKi: 95,
                                          zeroAngle: 0, directions: 0x08, angleKi: 0, isOfficial: true)
    static let angleKiOptions: [Int16] = [0, 2, 4, 6, 8, 10, 12]

    var values: [Int16] { [angleKp, angleKd, speedKp, speedKi, zeroAngle] }

    /// The new opcode packs the two absolute angle gains into the first word.
    /// The old five-value representation remains available for legacy firmware.
    var pidValues: [Int16] {
        guard !isOfficial, isValid else { return [] }
        return [angleKp | (angleKi << 8), angleKd, speedKp, speedKi, zeroAngle]
    }

    /// Official configuration packs 12-bit Kp and 4-bit actual Ki into word 0.
    var officialValues: [Int16] {
        guard isOfficial, isValid else { return [] }
        let word = UInt16(angleKp) | (UInt16(angleKi) << 12)
        return [Int16(bitPattern: word), angleKd, speedKp, speedKi, zeroAngle]
    }

    func forFirmware(supportsAngleKi: Bool) -> BalanceConfig {
        if supportsAngleKi { return self }
        var legacy = self
        legacy.angleKi = 0
        return legacy
    }

    var isValidForDirect0327: Bool {
        isOfficial && isValid && angleKi == 0 && directions & 0x20 == 0
    }

    var isValid: Bool {
        guard (-500...500).contains(zeroAngle), directions & 0x80 == 0,
              Self.angleKiOptions.contains(angleKi) else { return false }
        if isOfficial {
            return (50...2000).contains(angleKp) && (0...1200).contains(angleKd)
                && (0...2500).contains(speedKp) && (0...1000).contains(speedKi)
        }
        return (5...200).contains(angleKp) && (0...2000).contains(angleKd)
            && (0...25).contains(speedKp) && (0...300).contains(speedKi)
    }
}

enum BalanceState: UInt8 {
    case calibrating = 0
    case locked = 1
    case balancing = 2
    case fault = 3
    case linkLost = 4
    case jogging = 5
    case recovering = 6
}

struct BalanceTelemetry: Equatable {
    let sequence: UInt8
    let token: UInt16
    let state: BalanceState
    let faultCode: UInt8
    let batteryMV: UInt16
    /// Pitch and angular velocity in hundredths of a degree and tenths of a degree/s.
    let angle: Int16
    let angularVelocity: Int16
    let encoderM1: Int16
    let encoderM2: Int16
    /// Requested signed duty in permille, computed before the BSP safety gates.
    /// These fields do not measure the PWM pins or wheel displacement.
    let pwmM1: Int16
    let pwmM2: Int16
    let config: BalanceConfig
    let calibrationProgress: UInt8
    let flags: UInt8
    let droppedFrames: UInt16

    /// Tilt and sustained saturation may be recoverable on automatic 0327
    /// firmware. The direct-mode marker is required to identify that policy.
    var hasRecoveryFault: Bool {
        state == .fault && (faultCode == 4 || faultCode == 7) && pwmM1 == 0 && pwmM2 == 0
    }

    var canArm: Bool { flags & 0x01 != 0 }
    var canJog: Bool { flags & 0x02 != 0 }
    var heartbeatValid: Bool { flags & 0x04 != 0 }
    var supportsStartJog: Bool { flags & 0x08 != 0 }
    var supportsObservationJog: Bool { flags & 0x10 != 0 }
    var supportsAngleKi: Bool { flags >> 5 != 0 }

    func supportsJogMode(_ mode: JogMode) -> Bool {
        switch mode {
        case .normal: return true
        case .startTest: return supportsStartJog
        case .observation: return supportsObservationJog
        }
    }

    /// A matching requested PWM cannot confirm pin levels or mechanical movement.
    func matchesJogRequest(wheel: Int, direction: Int, mode: JogMode = .normal) -> Bool {
        guard state == .jogging, faultCode == 0,
              supportsJogMode(mode),
              let requested = mode.target(wheel: wheel, direction: direction, config: config) else { return false }
        return wheel == 1 ? (pwmM1 == requested && pwmM2 == 0)
                          : (pwmM2 == requested && pwmM1 == 0)
    }
}

struct BalanceJogReport: Equatable {
    let sequence: UInt8
    let wheel: UInt8
    let target: Int16
    let durationMS: UInt16
    let rawM1: Int16
    let rawM2: Int16
    let checkedCycles: UInt16
    let outputCycles: UInt16
    let minimumVM: UInt16
    let statusBits: UInt8

    var outputsZero: Bool { statusBits & 1 != 0 }
    var expiredNormally: Bool { statusBits & 2 != 0 }
}

struct BalanceObservationReport: Equatable {
    let sequence: UInt8
    let wheel: UInt8
    let aEdges: UInt16
    let bEdges: UInt16
    let forwardTransitions: UInt16
    let reverseTransitions: UInt16
    let invalidTransitions: UInt16
    let durationMS: UInt16
    let statesMask: UInt16

    /// Direction-independent bench evidence. These deliberately conservative
    /// heuristics flag cases to inspect; they never authorize a motion.
    func suggestsEncoderCheck(pulse: BalanceJogReport) -> Bool {
        guard pulse.sequence == sequence, pulse.wheel == wheel else { return false }
        let singlePhase = (aEdges == 0) != (bEdges == 0)
        let sampledNet = Int(forwardTransitions) - Int(reverseTransitions)
        let timerNet = Int(wheel == 1 ? pulse.rawM1 : pulse.rawM2)
        let nearlyZeroNet = abs(sampledNet) <= 2 || abs(timerNet) <= 2
        let edgeCount = Int(aEdges) + Int(bEdges)
        let sufficientEdges = edgeCount >= 8
        // On sustained counts, a >=15% A/B difference relative to total edges
        // is worth checking. Counting windows with only a few edges are noisy.
        let unevenPhases = edgeCount >= 64 && abs(Int(aEdges) - Int(bEdges)) * 100 >= edgeCount * 15
        return singlePhase || (sufficientEdges && nearlyZeroNet) || invalidTransitions > 0 || unevenPhases
    }
}

enum DirectBalanceMode: UInt8 {
    case manual = 1
    case automaticSpent = 2
    case automaticWaiting = 3
    case automaticBalancing = 4
    case automaticRecovering = 5

    var allowsManualArm: Bool { self == .manual || self == .automaticSpent }
}

struct BalanceRecoveryReport: Equatable {
    let sequence: UInt8
    /// Zero means no recovery command has run yet.
    let mode: UInt8
    let token: UInt16
    let stage: RecoveryStage
    let result: RecoveryResult
    let permissions: UInt8
    let initialAngle: Int16
    let closestAngle: Int16
    let peakAngularVelocity: UInt16
    let durationMS: UInt16
    let encoderM1: Int16
    var isDirect0327 = false
    var directMode: DirectBalanceMode?

    var recoveryMode: RecoveryMode? { RecoveryMode(rawValue: mode) }

    func permits(_ mode: RecoveryMode) -> Bool {
        !isDirect0327 && permissions & (1 << (mode.rawValue - 1)) != 0
    }

    func nearTelemetryToken(_ current: UInt16) -> Bool {
        min(token &- current, current &- token) <= 6
    }
}

/// Optional post-recovery engineering evidence. This frame has no permission
/// bits and never participates in the normal telemetry or control heartbeat.
struct BalanceRecoveryDiagnostics: Equatable {
    let sequence: UInt8
    let mode: UInt8
    let token: UInt16
    let wheelStopCode: UInt8
    let launchVerification: UInt8
    let m1Window: Int16
    let m2Window: Int16
    let m2Net: Int16
    let m2Edges: UInt16
    let maxDutyPermille: UInt16
    let firstDeviationMS: UInt16

    /// The caller supplies a matched terminal report from the current session.
    /// A later periodic result or an old retained result cannot pair at random:
    /// 0x84 follows its terminal 0x83 with a distinct, nearby ordinary token.
    func follows(_ completed: BalanceRecoveryReport, telemetryToken: UInt16) -> Bool {
        completed.stage == .finished && completed.result != .none &&
        completed.sequence == sequence && completed.mode == mode &&
        token == telemetryToken && (1...6).contains(token &- completed.token)
    }
}

/// Optional fault replay. Index zero is the trigger sample; its PWM fields
/// record the preceding requested output, before the fault shut it down.
struct BalanceFaultSample: Equatable, Identifiable {
    let faultCode: UInt8
    let sampleIndex: UInt8
    let token: UInt16
    let rollCD: Int16
    let pitchCD: Int16
    let gyroDPS10: Int16
    let encoderM1: Int16
    let encoderM2: Int16
    let pwmM1: Int16
    let pwmM2: Int16

    var id: UInt8 { sampleIndex }
    var ageMS: Int { Int(sampleIndex) * 20 }

    func matches(_ telemetry: BalanceTelemetry) -> Bool {
        telemetry.state == .fault && telemetry.faultCode == faultCode && telemetry.token == token
    }
}

enum BalanceIncomingFrame: Equatable {
    case telemetry(BalanceTelemetry)
    case jogReport(BalanceJogReport)
    case observationReport(BalanceObservationReport)
    case recoveryReport(BalanceRecoveryReport)
    case recoveryDiagnostics(BalanceRecoveryDiagnostics)
    case faultSample(BalanceFaultSample)
}

enum BalanceWire {
    static let header: [UInt8] = [0xa5, 0x5a, 0x01]
    static let telemetryHeader = header + [0x80]
    static let jogReportHeader = header + [0x81]
    static let observationReportHeader = header + [0x82]
    static let recoveryReportHeader = header + [0x83]
    static let recoveryDiagnosticsHeader = header + [0x84]
    static let faultSampleHeader = header + [0x85]
    static let commandLength = 20
    static let telemetryLength = 40
    static let jogReportLength = 24
    static let observationReportLength = 24
    static let recoveryReportLength = 24
    static let recoveryDiagnosticsLength = 24
    static let faultSampleLength = 24

    static func crc16<C: Collection>(_ bytes: C) -> UInt16 where C.Element == UInt8 {
        var crc: UInt16 = 0xffff
        for byte in bytes {
            crc ^= UInt16(byte) << 8
            for _ in 0..<8 {
                let high = crc & 0x8000 != 0
                crc <<= 1
                if high { crc ^= 0x1021 }
            }
        }
        return crc
    }

    private static func config(_ values: [Int16], directions: UInt8, angleKi: Int16,
                               isOfficial: Bool = false) -> BalanceConfig {
        BalanceConfig(angleKp: values[0], angleKd: values[1], speedKp: values[2],
                      speedKi: values[3], zeroAngle: values[4], directions: directions,
                      angleKi: angleKi, isOfficial: isOfficial)
    }

    /// Decode all configuration commands with strict, profile-specific ranges.
    static func configuration(_ kind: BalanceCommand, flag: UInt8, values: [Int16]) -> BalanceConfig? {
        guard values.count == 5, [.configure, .configurePID, .configureOfficial].contains(kind) else { return nil }
        var fields = values
        var angleKi: Int16 = 0
        if kind == .configurePID {
            let packed = UInt16(bitPattern: fields[0])
            fields[0] = Int16(packed & 0xff)
            angleKi = Int16(packed >> 8)
        } else if kind == .configureOfficial {
            let packed = UInt16(bitPattern: fields[0])
            fields[0] = Int16(packed & 0x0fff)
            angleKi = Int16(packed >> 12)
        }
        let proposal = config(fields, directions: flag, angleKi: angleKi, isOfficial: kind == .configureOfficial)
        return proposal.isValid ? proposal : nil
    }

    /// Returns an empty Data for invalid command arguments, preventing their transmission.
    static func command(
        _ kind: BalanceCommand,
        sequence: UInt8,
        token: UInt16,
        flag: UInt8 = 0,
        values: [Int16] = []
    ) -> Data {
        guard values.count <= 5 else { return Data() }
        let padded = values + Array(repeating: Int16(0), count: 5 - values.count)
        let tailIsZero = padded.dropFirst(2).allSatisfy { $0 == 0 }
        switch kind {
        case .drive:
            guard flag == 0,
                  (-1000...1000).contains(padded[0]),
                  (-1000...1000).contains(padded[1]),
                  tailIsZero else { return Data() }
        case .arm:
            guard flag == 0xa5, padded.allSatisfy({ $0 == 0 }) else { return Data() }
        case .disarm, .emergencyStop, .recalibrate:
            guard flag == 0, padded.allSatisfy({ $0 == 0 }) else { return Data() }
        case .configure, .configurePID, .configureOfficial:
            guard configuration(kind, flag: flag, values: values) != nil else { return Data() }
        case .recover:
            guard flag == 0x96, (1...3).contains(padded[0]),
                  padded.dropFirst().allSatisfy({ $0 == 0 }) else { return Data() }
        case .jog, .startJog, .observeJog:
            guard let mode = JogMode(command: kind), flag == mode.confirmationFlag, (1...2).contains(padded[0]),
                  padded[1] == -1 || padded[1] == 1, tailIsZero else { return Data() }
        }

        var bytes = header + [kind.rawValue, sequence, flag]
        append(token, to: &bytes)
        for value in padded { append(UInt16(bitPattern: value), to: &bytes) }
        let crc = crc16(bytes)
        append(crc, to: &bytes)
        return Data(bytes)
    }

    private static func append(_ value: UInt16, to bytes: inout [UInt8]) {
        bytes.append(UInt8(truncatingIfNeeded: value))
        bytes.append(UInt8(truncatingIfNeeded: value >> 8))
    }

    private static func unsigned(_ bytes: [UInt8], at offset: Int) -> UInt16 {
        UInt16(bytes[offset]) | (UInt16(bytes[offset + 1]) << 8)
    }

    private static func signed(_ bytes: [UInt8], at offset: Int) -> Int16 {
        Int16(bitPattern: unsigned(bytes, at: offset))
    }

    static func parseTelemetry(_ bytes: [UInt8]) -> BalanceTelemetry? {
        guard bytes.count == telemetryLength,
              bytes.starts(with: telemetryHeader),
              crc16(bytes.prefix(38)) == unsigned(bytes, at: 38),
              let state = BalanceState(rawValue: bytes[8]) else { return nil }

        let settings = (0..<5).map { signed(bytes, at: 24 + 2 * $0) }
        let kiSlot = bytes[35] >> 5
        let angleKi = kiSlot == 0 ? 0 : Int16(kiSlot - 1) * 2
        let config = config(settings, directions: bytes[5] & 0x7f, angleKi: angleKi,
                            isOfficial: bytes[5] & 0x80 != 0)
        guard config.isValid, bytes[34] <= 100 else { return nil }
        return BalanceTelemetry(
            sequence: bytes[4], token: unsigned(bytes, at: 6), state: state, faultCode: bytes[9],
            batteryMV: unsigned(bytes, at: 10), angle: signed(bytes, at: 12),
            angularVelocity: signed(bytes, at: 14),
            encoderM1: signed(bytes, at: 16), encoderM2: signed(bytes, at: 18),
            pwmM1: signed(bytes, at: 20), pwmM2: signed(bytes, at: 22),
            config: config, calibrationProgress: bytes[34], flags: bytes[35],
            droppedFrames: unsigned(bytes, at: 36)
        )
    }

    static func parseJogReport(_ bytes: [UInt8]) -> BalanceJogReport? {
        guard bytes.count == jogReportLength, bytes.starts(with: jogReportHeader),
              crc16(bytes.prefix(22)) == unsigned(bytes, at: 22),
              (1...2).contains(bytes[5]), bytes[20] & 0xfc == 0, bytes[21] == 0 else { return nil }
        let target = signed(bytes, at: 6)
        let checked = unsigned(bytes, at: 14)
        let output = unsigned(bytes, at: 16)
        guard [-240, -120, 120, 240].contains(target), checked <= output else { return nil }
        return BalanceJogReport(sequence: bytes[4], wheel: bytes[5], target: target,
                                durationMS: unsigned(bytes, at: 8), rawM1: signed(bytes, at: 10),
                                rawM2: signed(bytes, at: 12), checkedCycles: checked, outputCycles: output,
                                minimumVM: unsigned(bytes, at: 18), statusBits: bytes[20])
    }

    static func parseObservationReport(_ bytes: [UInt8]) -> BalanceObservationReport? {
        guard bytes.count == observationReportLength, bytes.starts(with: observationReportHeader),
              crc16(bytes.prefix(22)) == unsigned(bytes, at: 22),
              (1...2).contains(bytes[5]), bytes[20] == 0, bytes[21] == 0 else { return nil }
        let mask = unsigned(bytes, at: 18)
        guard mask & 0xfff0 == 0 else { return nil }
        return BalanceObservationReport(sequence: bytes[4], wheel: bytes[5],
            aEdges: unsigned(bytes, at: 6), bEdges: unsigned(bytes, at: 8),
            forwardTransitions: unsigned(bytes, at: 10), reverseTransitions: unsigned(bytes, at: 12),
            invalidTransitions: unsigned(bytes, at: 14), durationMS: unsigned(bytes, at: 16),
            statesMask: mask)
    }

    static func parseRecoveryReport(_ bytes: [UInt8]) -> BalanceRecoveryReport? {
        guard bytes.count == recoveryReportLength, bytes.starts(with: recoveryReportHeader),
              crc16(bytes.prefix(22)) == unsigned(bytes, at: 22),
              bytes[5] <= 3, let stage = RecoveryStage(rawValue: bytes[8]),
              let result = RecoveryResult(rawValue: bytes[9]),
              bytes[10] & 0xf8 == 0, bytes[11] <= 5 else { return nil }
        let directMode = DirectBalanceMode(rawValue: bytes[11])
        let direct = directMode != nil
        if direct {
            // Direct-upright advertises only a capability alongside token and
            // CRC; it has no recovery action, progress or permission payload.
            guard bytes[4] == 0, bytes[5] == 0, stage == .idle, result == .none,
                  bytes[10] == 0, bytes[12..<22].allSatisfy({ $0 == 0 }) else { return nil }
        }
        return BalanceRecoveryReport(
            sequence: bytes[4], mode: bytes[5], token: unsigned(bytes, at: 6),
            stage: stage, result: result, permissions: bytes[10],
            initialAngle: signed(bytes, at: 12), closestAngle: signed(bytes, at: 14),
            peakAngularVelocity: unsigned(bytes, at: 16), durationMS: unsigned(bytes, at: 18),
            encoderM1: signed(bytes, at: 20), isDirect0327: direct, directMode: directMode)
    }

    static func parseRecoveryDiagnostics(_ bytes: [UInt8]) -> BalanceRecoveryDiagnostics? {
        guard bytes.count == recoveryDiagnosticsLength, bytes.starts(with: recoveryDiagnosticsHeader),
              crc16(bytes.prefix(22)) == unsigned(bytes, at: 22),
              (1...3).contains(bytes[5]), bytes[8] <= 5, bytes[9] <= 2 else { return nil }
        let duty = unsigned(bytes, at: 18)
        guard duty <= 650 else { return nil }
        return BalanceRecoveryDiagnostics(sequence: bytes[4], mode: bytes[5],
            token: unsigned(bytes, at: 6), wheelStopCode: bytes[8], launchVerification: bytes[9],
            m1Window: signed(bytes, at: 10), m2Window: signed(bytes, at: 12),
            m2Net: signed(bytes, at: 14), m2Edges: unsigned(bytes, at: 16),
            maxDutyPermille: duty, firstDeviationMS: unsigned(bytes, at: 20))
    }

    static func parseFaultSample(_ bytes: [UInt8]) -> BalanceFaultSample? {
        guard bytes.count == faultSampleLength, bytes.starts(with: faultSampleHeader),
              crc16(bytes.prefix(22)) == unsigned(bytes, at: 22),
              (1...10).contains(bytes[4]), bytes[5] <= 24 else { return nil }
        return BalanceFaultSample(faultCode: bytes[4], sampleIndex: bytes[5],
                                  token: unsigned(bytes, at: 6), rollCD: signed(bytes, at: 8),
                                  pitchCD: signed(bytes, at: 10), gyroDPS10: signed(bytes, at: 12),
                                  encoderM1: signed(bytes, at: 14), encoderM2: signed(bytes, at: 16),
                                  pwmM1: signed(bytes, at: 18), pwmM2: signed(bytes, at: 20))
    }

}

struct BalanceParser {
    private var buffer: [UInt8] = []

    mutating func reset() { buffer.removeAll(keepingCapacity: true) }

    /// Compatibility entry point for telemetry-only clients.
    mutating func append(_ data: Data) -> [BalanceTelemetry] {
        appendFrames(data).compactMap {
            if case .telemetry(let frame) = $0 { return frame }
            return nil
        }
    }

    /// All frame types in stream order. The buffer remains bounded by the
    /// larger telemetry frame even when receiving malformed input.
    mutating func appendFrames(_ data: Data) -> [BalanceIncomingFrame] {
        var frames: [BalanceIncomingFrame] = []
        for byte in data {
            buffer.append(byte)
            while !buffer.isEmpty {
                let prefixLength = min(buffer.count, BalanceWire.header.count)
                guard buffer.prefix(prefixLength).elementsEqual(BalanceWire.header.prefix(prefixLength)) else {
                    buffer.removeFirst()
                    continue
                }
                guard buffer.count >= 4 else { break }
                let length: Int
                switch buffer[3] {
                case 0x80: length = BalanceWire.telemetryLength
                case 0x81: length = BalanceWire.jogReportLength
                case 0x82: length = BalanceWire.observationReportLength
                case 0x83: length = BalanceWire.recoveryReportLength
                case 0x84: length = BalanceWire.recoveryDiagnosticsLength
                case 0x85: length = BalanceWire.faultSampleLength
                default:
                    buffer.removeFirst()
                    continue
                }
                guard buffer.count >= length else { break }
                let candidate = Array(buffer.prefix(length))
                let decoded: BalanceIncomingFrame?
                switch buffer[3] {
                case 0x80: decoded = BalanceWire.parseTelemetry(candidate).map(BalanceIncomingFrame.telemetry)
                case 0x81: decoded = BalanceWire.parseJogReport(candidate).map(BalanceIncomingFrame.jogReport)
                case 0x82: decoded = BalanceWire.parseObservationReport(candidate).map(BalanceIncomingFrame.observationReport)
                case 0x83: decoded = BalanceWire.parseRecoveryReport(candidate).map(BalanceIncomingFrame.recoveryReport)
                case 0x84: decoded = BalanceWire.parseRecoveryDiagnostics(candidate).map(BalanceIncomingFrame.recoveryDiagnostics)
                case 0x85: decoded = BalanceWire.parseFaultSample(candidate).map(BalanceIncomingFrame.faultSample)
                default: decoded = nil
                }
                if let decoded {
                    frames.append(decoded)
                    buffer.removeFirst(length)
                } else {
                    // Reconsider overlapping and split headers after CRC rejection.
                    buffer.removeFirst()
                }
            }
        }
        return frames
    }
}

/// Matches a diagnostic jog pulse / observation report to the most recent
/// submitted pulse within its bounded response window.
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
