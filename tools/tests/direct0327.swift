// A headless Mac wire/policy peer for direct0327_swift.py. The JSON is test
// orchestration only; opaque Data carries the production serial frames.
import Foundation

private struct Request: Decodable {
    let action: String
    let nowMS: Int
    let frames: Data
}
private struct Reply: Encodable {
    let command: Data
    let token: UInt16?
    let state: UInt8?
    let fault: UInt8?
    let calibrationProgress: UInt8?
    let directions: UInt8?
    let angleKp: Int16?
    let angleKi: Int16?
    let direct: Bool
    let directMode: UInt8?
    let driveReady: Bool
    let capabilityFresh: Bool
    let ready: Bool
}

private struct Peer {
    var parser = BalanceParser()
    var telemetry: BalanceTelemetry?
    var capability: BalanceRecoveryReport?
    var telemetryMS: Int?
    var capabilityMS: Int?
    var neutralSince: Int?
    var heartbeatMS: Int?
    var samples = 0
    var sync = AutoNeutralSync()
    var autoPermit = false
    var autoTakeoverInhibited = false
    var manualArmRequested = false
    var sequence: UInt8 = 250
    var desired = BalanceConfig.direct0327

    mutating func handle(_ request: Request) -> Reply {
        let now = request.nowMS
        if request.action == "reset" {
            self = Peer()
        }
        if !request.frames.isEmpty {
            // Exercise the same parser with partial headers and concatenated
            // ordinary and capability frames, as in a streamed BT connection.
            var frames: [BalanceIncomingFrame] = []
            for start in stride(from: 0, to: request.frames.count, by: 9) {
                let end = min(start + 9, request.frames.count)
                frames += parser.appendFrames(request.frames.subdata(in: start..<end))
            }
            precondition(frames.count == (request.frames.count == 40 ? 1 : 2),
                         "QEMU telemetry/capability did not decode")
            for frame in frames {
                switch frame {
                case .telemetry(let t):
                    if let previous = telemetry {
                        precondition(t.token == previous.token &+ 1)
                    } else {
                        sequence = t.sequence &+ 1
                        desired = t.config
                    }
                    precondition(t.config.isOfficial && t.config.directions == 0x08)
                    precondition(t.config.angleKi == 0 && t.config.isValidForDirect0327)
                    precondition(t.droppedFrames == 0)
                    telemetry = t
                    telemetryMS = now
                    samples += 1
                case .recoveryReport(let r):
                    precondition(r.isDirect0327 && r.token == telemetry?.token)
                    precondition(r.mode == 0 && r.permissions == 0)
                    precondition(RecoveryMode.allCases.allSatisfy { !r.permits($0) })
                    if r.directMode == .automaticBalancing && capability?.directMode != .automaticBalancing {
                        sync.reset()
                        neutralSince = nil
                        autoPermit = false
                    }
                    capability = r
                    capabilityMS = now
                case .faultSample(let sample):
                    guard let telemetry else { fatalError("Missing paired fault telemetry") }
                    precondition(sample.matches(telemetry))
                default:
                    fatalError("Unexpected side report during direct balance")
                }
            }
        }

        let direct = capability?.isDirect0327 == true
        let fresh = telemetryMS.map { (0...150).contains(now - $0) } ?? false
        let capabilityFresh = fresh && (capabilityMS.map { (0...750).contains(now - $0) } ?? false)
            && (telemetry.map { capability?.nearTelemetryToken($0.token) == true } ?? false)
        let route = BalanceStart.route(telemetry: telemetry, hasRecoveryReport: capability != nil,
                                      demoMode: false, sampleCount: samples, isDirect0327: direct, directMode: capability?.directMode)
        if direct {
            precondition(route == (capability?.directMode?.allowsManualArm == true ?
                                    .direct0327Arm : .direct0327Automatic))
        } else if telemetry?.config.isOfficial == true {
            precondition(route == .recovery)
        }
        let neutral = (neutralSince.map { now - $0 >= 150 } ?? false) &&
            (heartbeatMS.map { now - $0 <= 125 } ?? false)
        let ready = route == .direct0327Arm && neutral && telemetry.map {
            $0.config == desired && BalanceStart.directArmReady($0, capabilityFresh: capabilityFresh)
        } == true

        let autoHealthy = !autoTakeoverInhibited && telemetry.map {
            BalanceStart.automaticDriveHealthy($0, report: capability, capabilityFresh: capabilityFresh,
                                               configMatches: $0.config == desired)
        } == true
        if autoHealthy, let t = telemetry {
            if !autoPermit {
                let ack = sync.confirmed(by: t, now: Double(now) / 1000)
                autoPermit = ack && neutral
            }
        } else if autoPermit {
            autoPermit = false
            sync.reset()
        }

        func packet(_ kind: BalanceCommand, flag: UInt8 = 0, values: [Int16] = []) -> Data {
            guard let t = telemetry else { return Data() }
            let data = BalanceWire.command(kind, sequence: sequence, token: t.token,
                                           flag: flag, values: values)
            precondition(data.count == BalanceWire.commandLength)
            return data
        }
        var command = Data()
        switch request.action {
        case "reset", "poll":
            break
        case "neutral":
            if fresh {
                command = packet(.drive)
                if neutralSince == nil || (heartbeatMS.map { now - $0 > 125 } ?? true) {
                    neutralSince = now
                }
                heartbeatMS = now
                if let telemetry { sync.record(sequence: sequence, token: telemetry.token, now: Double(now) / 1000) }
            }
        case "configure":
            precondition(ready && telemetry?.state == .locked)
            desired.angleKp = 1800
            precondition(desired.directions == 0x08 && desired.isValidForDirect0327)
            command = packet(.configureOfficial, flag: desired.directions, values: desired.officialValues)
        case "arm":
            if ready {
                command = packet(.arm, flag: 0xa5)
                manualArmRequested = true
            }
        case "turnPositive", "turnNegative":
            if fresh && telemetry?.state == .balancing &&
                (autoPermit || (capability?.directMode?.allowsManualArm == true && manualArmRequested)) {
                command = packet(.drive, values: [0, request.action == "turnPositive" ? 1000 : -1000])
                neutralSince = nil
                heartbeatMS = now
            }
        case "disarm":
            command = packet(.disarm)
            autoTakeoverInhibited = true
            autoPermit = false
            manualArmRequested = false
            sync.reset()
            neutralSince = nil
            heartbeatMS = nil
        case "emergencyStop":
            command = packet(.emergencyStop)
            autoTakeoverInhibited = true
            autoPermit = false
            manualArmRequested = false
            sync.reset()
            neutralSince = nil
            heartbeatMS = nil
        default:
            fatalError("Unknown harness operation")
        }
        if !command.isEmpty { sequence &+= 1 }
        return Reply(command: command, token: telemetry?.token,
                     state: telemetry?.state.rawValue, fault: telemetry?.faultCode,
                     calibrationProgress: telemetry?.calibrationProgress, directions: telemetry?.config.directions, angleKp: telemetry?.config.angleKp,
                     angleKi: telemetry?.config.angleKi, direct: direct,
                     directMode: capability?.directMode?.rawValue, driveReady: autoPermit,
                     capabilityFresh: capabilityFresh, ready: ready)
    }
}

@main
struct Direct0327Peer {
    static func main() throws {
        var peer = Peer()
        let decoder = JSONDecoder()
        let encoder = JSONEncoder()
        while let line = readLine() {
            let request = try decoder.decode(Request.self, from: Data(line.utf8))
            let reply = peer.handle(request)
            try FileHandle.standardOutput.write(contentsOf: encoder.encode(reply) + Data([10]))
        }
    }
}
