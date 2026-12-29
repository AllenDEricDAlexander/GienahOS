// Swift side of embedded/apps/balance/tests/mac_link.rs. No Bluetooth or UI.
import Foundation

@main
struct LinkPeer {
    static func main() {
        var parser = BalanceParser()
        var sequence: UInt8 = 240
        var jogSequence: UInt8?
        var recoverySeq: UInt8?
        var latest: BalanceRecoveryReport?
        var done = false
        var start: BalanceStart?
        var startSeq: UInt8?
        var acquired = false
        var completedDiagnostics = [UInt8]()
        for n in 0...215 {
            let bytes = FileHandle.standardInput.readData(ofLength: BalanceWire.telemetryLength)
            precondition(bytes.count == 40)
            precondition(parser.append(bytes.prefix(9)).isEmpty)
            let reports = parser.append(bytes.suffix(31))
            precondition(reports.count == 1)
            let t = reports[0]
            precondition(t.token == UInt16(n + 1) && t.batteryMV == 11760)
            precondition(t.droppedFrames == 0)
            if n == 23 || n == 60 {
                let d = FileHandle.standardInput.readData(ofLength: 24)
                precondition(parser.appendFrames(d.prefix(3)).isEmpty)
                let result = parser.appendFrames(d.dropFirst(3))
                guard result.count == 1, case .jogReport(let item) = result[0] else {
                    fatalError("Missing diagnostic")
                }
                precondition(item.sequence == jogSequence && item.wheel == (n == 23 ? 1 : 2))
                precondition(item.target == (n == 23 ? 120 : -240))
                precondition(item.checkedCycles == (n == 23 ? 20 : 30))
                precondition(item.durationMS == item.checkedCycles * 5 && item.minimumVM == 11760)
                precondition(item.checkedCycles == item.outputCycles && item.expiredNormally && item.outputsZero)
                jogSequence = nil
            }
            if n == 111 {
                let d = FileHandle.standardInput.readData(ofLength: 48)
                let frames = parser.appendFrames(d)
                guard frames.count == 2, case .jogReport(let pulse) = frames[0],
                      case .observationReport(let ab) = frames[1] else { fatalError("Missing A/B observation") }
                precondition(pulse.sequence == jogSequence && pulse.wheel == 1 && pulse.target == -240)
                precondition(pulse.checkedCycles == 600 && pulse.durationMS == 3000 && pulse.rawM1 == 2400)
                precondition(pulse.expiredNormally && pulse.outputsZero)
                precondition(ab.sequence == pulse.sequence && ab.wheel == 1 && ab.durationMS == 3000)
                precondition(ab.aEdges == 1200 && ab.bEdges == 1200 && ab.statesMask == 15)
                precondition(ab.forwardTransitions == 2400 && ab.reverseTransitions == 0 && ab.invalidTransitions == 0)
                jogSequence = nil
            }
            let side = FileHandle.standardInput.readData(ofLength: 24)
            if side.starts(with: BalanceWire.recoveryDiagnosticsHeader) {
                let events = parser.appendFrames(side)
                guard events.count == 1, case .recoveryDiagnostics(let d) = events[0],
                      let latest, d.follows(latest, telemetryToken: t.token) else {
                    fatalError("Unpaired recovery diagnostics")
                }
                precondition(d.m1Window == 0 && d.m2Window == 0 && d.m2Net == 0 && d.m2Edges == 0)
                precondition(d.launchVerification == 0 && d.wheelStopCode == 0)
                precondition(d.maxDutyPermille > 0 && d.maxDutyPermille <= 160)
                completedDiagnostics.append(d.mode)
            } else if side.first == 0xa5 {
                let events = parser.appendFrames(side)
                guard events.count == 1, case .recoveryReport(let r) = events[0] else {
                    fatalError("Missing recovery frame")
                }
                precondition(r.token == t.token)
                latest = r
                if let recoverySeq, r.sequence == recoverySeq && r.result == .shortTestComplete {
                    precondition(r.durationMS == 500 && r.recoveryMode == .shortBalanceTest)
                    done = true
                }
                // The side channel keeps the last result after a later disarm.
                if !acquired, let startSeq, r.sequence == startSeq && r.result == .balanceAcquired {
                    precondition(r.stage == .finished && r.recoveryMode == .selfRise)
                    precondition(t.state == .balancing)
                    acquired = true
                }
            }
            func packet(_ kind: BalanceCommand, _ values: [Int16] = [], flag: UInt8 = 0) -> Data {
                defer { sequence &+= 1 }
                let data = BalanceWire.command(kind, sequence: sequence, token: t.token,
                                               flag: flag, values: values)
                precondition(data.count == 20)
                return data
            }
            let first: Data
            switch n {
            case 0:
                precondition(t.state == .calibrating && !t.canArm)
                first = packet(.drive)
            case 18:
                precondition(t.state == .locked && t.canArm)
                precondition(t.config == .official)
                var tune = t.config
                tune.angleKp = 1800
                tune.zeroAngle = -10
                first = packet(.configureOfficial, tune.officialValues, flag: tune.directions)
            case 19:
                precondition(t.supportsAngleKi && t.config.angleKi == 0)
                precondition(t.config.angleKp == 1800 && t.config.zeroAngle == -10)
                first = packet(.drive)
            case 65:
                precondition(t.state == .locked && t.supportsAngleKi)
                var adjusted = t.config
                adjusted.angleKi = 6
                first = packet(.configureOfficial, adjusted.officialValues, flag: adjusted.directions)
            case 66:
                precondition(!t.canArm && !t.canJog) // configuration restarted the settle window
                precondition(t.config.angleKi == 6 && t.config.angleKp == 1800 && t.config.zeroAngle == -10)
                first = packet(.drive)
            case 21:
                precondition(t.canJog)
                jogSequence = sequence
                first = packet(.jog, [1, -1], flag: 0xa5)
            case 22:
                precondition(t.state == .jogging && t.pwmM1 == 120 && t.pwmM2 == 0)
                first = packet(.drive)
            case 23:
                precondition(t.state == .locked && t.pwmM1 == 0 && !t.canJog)
                first = packet(.drive)
            case 26, 36:
                precondition(t.canArm)
                first = packet(.arm, flag: 0xa5)
            case 27:
                precondition(t.state == .balancing)
                first = packet(.drive, [250, 400])
            case 28...32:
                if n == 28 { precondition(t.pwmM1 < t.pwmM2) }
                FileHandle.standardOutput.write(Data(repeating: 0, count: 40))
                continue
            case 33:
                precondition(t.state == .linkLost && !t.heartbeatValid)
                first = packet(.drive)
            case 37:
                precondition(t.state == .balancing)
                first = packet(.emergencyStop)
            case 38:
                precondition(t.state == .fault && t.faultCode == 5)
                precondition(t.pwmM1 == 0 && t.pwmM2 == 0)
                first = packet(.drive)
            case 40:
                first = packet(.recalibrate)
            case 41:
                precondition(t.state == .calibrating && !t.canArm)
                first = packet(.drive)
            case 58:
                precondition(t.state == .locked && t.canJog && t.supportsStartJog)
                jogSequence = sequence
                first = packet(.startJog, [2, 1], flag: 0x5a)
            case 59:
                precondition(t.matchesJogRequest(wheel: 2, direction: 1, mode: .startTest))
                first = packet(.drive)
            case 60:
                precondition(t.state == .locked && t.pwmM2 == 0 && !t.canJog)
                first = packet(.drive)
            case 80:
                precondition(t.canJog && t.supportsObservationJog)
                jogSequence = sequence
                first = packet(.observeJog, [1, 1], flag: 0xc3)
            case 81...110:
                precondition(t.matchesJogRequest(wheel: 1, direction: 1, mode: .observation))
                first = packet(.drive)
            case 111:
                precondition(t.state == .locked && !t.canJog && t.pwmM1 == 0)
                first = packet(.drive)
            case 145:
                precondition(t.state == .locked && latest?.permits(.shortBalanceTest) == true)
                recoverySeq = sequence
                first = packet(.recover, [3], flag: 0x96)
            case 146...150:
                precondition(t.state == .recovering && !t.canArm && !t.canJog)
                first = packet(.drive)
            case 151:
                precondition(done && t.state == .locked && t.pwmM1 == 0 && t.pwmM2 == 0)
                first = packet(.drive)
            case 190:
                // Confirm once during cooldown. Only a fresh paired report
                // from the controller can release this request.
                precondition(t.state == .locked && latest?.permits(.selfRise) == false)
                start = BalanceStart(token: t.token, configuration: t.config, started: Double(n) / 10)
                first = packet(.drive)
            case 191...208:
                if let decision = start?.evaluate(t, report: latest, now: Double(n) / 10,
                                                  neutral: true, recent: true, canContinue: true) {
                    precondition(decision != .cancel)
                    if decision == .send {
                        precondition(startSeq == nil && latest?.token == t.token)
                        startSeq = sequence
                        start = nil
                        first = packet(.recover, [2], flag: 0x96)
                        break
                    }
                }
                first = packet(.drive)
            case 213:
                precondition(acquired && t.state == .balancing)
                first = packet(.disarm)
            case 215:
                precondition(t.state == .locked && t.pwmM1 == 0 && t.pwmM2 == 0)
                precondition(completedDiagnostics == [3, 2])
                first = packet(.drive)
            default:
                first = packet(.drive)
            }
            let second = n == 27 ? packet(.drive, [250, 400]) : packet(.drive)
            FileHandle.standardOutput.write(first + second)
        }
    }
}
