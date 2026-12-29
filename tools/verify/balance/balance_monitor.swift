import Darwin
import Foundation
import IOBluetooth

private let usage = """
Usage:
  balance_monitor --replay raw.bin [--out NEW_DIRECTORY]
  balance_monitor --live --device EXACT_NAME_OR_CLASSIC_ID --seconds N --out NEW_DIRECTORY

Replay is the offline default. Without --out, replay writes beside its input
as <filename>.monitor. Live requires an idle, paired classic Bluetooth SPP
device and an explicit duration (including connection time). No UART or
Bluetooth commands are sent. Creating an empty 'stop' file in the output
directory ends a live capture early. Existing captures are never overwritten.
"""

private struct MonitorError: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
}

private struct Options {
    enum Mode {
        case replay(URL)
        case live(device: String, seconds: TimeInterval)
    }

    let mode: Mode
    let out: URL

    init(_ arguments: [String]) throws {
        var replay: String?
        var live = false
        var device: String?
        var seconds: TimeInterval?
        var out: URL?
        var index = 0
        var seen = Set<String>()
        while index < arguments.count {
            let flag = arguments[index]
            index += 1
            guard seen.insert(flag).inserted else { throw MonitorError("Duplicate option: \(flag)") }
            if flag == "--live" {
                live = true
                continue
            }
            guard ["--replay", "--device", "--seconds", "--out"].contains(flag),
                  index < arguments.count, !arguments[index].hasPrefix("--") else {
                throw MonitorError("Unknown or incomplete option: \(flag)")
            }
            let value = arguments[index]
            index += 1
            switch flag {
            case "--replay": replay = value
            case "--device": device = value
            case "--seconds":
                guard let duration = Double(value), duration.isFinite, duration > 0 else {
                    throw MonitorError("--seconds must be a finite positive number")
                }
                seconds = duration
            case "--out": out = URL(fileURLWithPath: value, isDirectory: true)
            default: break
            }
        }
        if live {
            guard replay == nil, let device, !device.isEmpty, let seconds, let out,
                  !device.hasPrefix("serial:"), !device.hasPrefix("/dev/") else {
                throw MonitorError("Live requires --device, --seconds and --out; only classic SPP is supported")
            }
            self.mode = .live(device: device, seconds: seconds)
            self.out = out
        } else {
            guard let replay, device == nil, seconds == nil else {
                throw MonitorError("Specify --replay raw.bin, or explicitly select --live")
            }
            let input = URL(fileURLWithPath: replay).standardizedFileURL.resolvingSymlinksInPath()
            let attributes = try FileManager.default.attributesOfItem(atPath: input.path)
            guard attributes[.type] as? FileAttributeType == .typeRegular else {
                throw MonitorError("Replay accepts only a regular local file")
            }
            self.mode = .replay(input)
            self.out = out ?? input.deletingLastPathComponent()
                .appendingPathComponent(input.lastPathComponent + ".monitor", isDirectory: true)
        }
    }
}

private func faultName(_ code: UInt8) -> String {
    switch code {
    case 0: return "none"
    case 1: return "imu"
    case 2: return "timing"
    case 3: return "power"
    case 4: return "pose_limit"
    case 5: return "emergency_stop"
    case 6: return "encoder_or_wheel_speed"
    case 7: return "sustained_saturation"
    case 8: return "serial"
    case 9: return "jog_output"
    case 10: return "observation_jog"
    default: return "unknown_\(code)"
    }
}

private func stderrLine(_ text: String) {
    fputs(text + "\n", stderr)
}

private func csv(_ fields: [String]) -> Data {
    Data((fields.joined(separator: ",") + "\n").utf8)
}

@MainActor
private final class Capture {
    private struct Ordinary {
        let frame: BalanceTelemetry
        let number: Int
        let arrival: String
        let event: Int?
    }

    private let folder: URL
    private let raw: FileHandle
    private let telemetry: FileHandle
    private let modes: FileHandle
    private let faults: FileHandle
    private var parser = BalanceParser()
    private var pending: Ordinary?
    private var latestMode: BalanceRecoveryReport?
    private var previous: BalanceTelemetry?
    private var faultEvent: Int?
    private var events = 0
    private var reasons: [UInt8: Int] = [:]
    private var observedModes = Set<UInt8>()
    private var bytes = 0
    private(set) var ordinaryCount = 0
    private var modeCount = 0
    private var faultCount = 0
    private var unmatchedFaultCount = 0
    private var tokenDiscontinuities = 0

    var failure: String?
    var lastOrdinaryAt: TimeInterval?

    init(folder: URL) throws {
        self.folder = folder
        let fm = FileManager.default
        try fm.createDirectory(at: folder, withIntermediateDirectories: true)
        let names = ["raw.bin", "telemetry.csv", "modes.csv", "fault_samples.csv", "summary.txt"]
        guard !names.contains(where: { fm.fileExists(atPath: folder.appendingPathComponent($0).path) }) else {
            throw MonitorError("Capture output already exists; choose a different directory")
        }
        func create(_ name: String, header: String = "") throws -> FileHandle {
            let path = folder.appendingPathComponent(name)
            try Data(header.utf8).write(to: path, options: .withoutOverwriting)
            let handle = try FileHandle(forWritingTo: path)
            try handle.seekToEnd()
            return handle
        }
        raw = try create("raw.bin")
        telemetry = try create("telemetry.csv", header:
            "frame,arrival_s,token,seq,state,fault,fault_event,mode_marker,mode_token,vm_mV,angle_cd,rate_dps10,M1_counts,M2_counts,M1_pwm_permille,M2_pwm_permille,flags,calibration,rejected,directions,angle_kp_x10,angle_ki,gyro_raw_kd_x1000,speed_kp_x100,speed_ki_x1000,zero_cd\n")
        modes = try create("modes.csv", header:
            "arrival_s,token,seq,mode_marker,recovery_action,stage,result,permissions\n")
        faults = try create("fault_samples.csv", header:
            "arrival_s,token,fault,fault_event,matches_ordinary,mode_marker,mode_token,sample_index,age_ms,roll_cd,pitch_cd,gyro_dps10,M1_counts,M2_counts,M1_pwm_permille,M2_pwm_permille\n")
    }

    private func modeFields(token: UInt16) -> [String] {
        // Mark the token from which the mode originated. A periodic marker
        // may precede the ordinary report by up to six 100 ms tokens.
        guard let latestMode, token &- latestMode.token <= 6 else { return ["", ""] }
        return [String(latestMode.directMode?.rawValue ?? 0), String(latestMode.token)]
    }

    private func flushOrdinary() throws {
        guard let ordinary = pending else { return }
        let t = ordinary.frame
        let row = [String(ordinary.number), ordinary.arrival, String(t.token), String(t.sequence),
                   String(t.state.rawValue), String(t.faultCode), ordinary.event.map(String.init) ?? ""]
            + modeFields(token: t.token)
            + [String(t.batteryMV), String(t.angle), String(t.angularVelocity),
               String(t.encoderM1), String(t.encoderM2), String(t.pwmM1), String(t.pwmM2),
               String(t.flags), String(t.calibrationProgress), String(t.droppedFrames),
               String(t.config.directions), String(t.config.angleKp), String(t.config.angleKi),
               String(t.config.angleKd), String(t.config.speedKp), String(t.config.speedKi),
               String(t.config.zeroAngle)]
        try telemetry.write(contentsOf: csv(row))
        pending = nil
    }

    func accept(_ data: Data, arrival: TimeInterval?, now: TimeInterval) throws {
        try raw.write(contentsOf: data)
        bytes += data.count
        let stamp = arrival.map { String(format: "%.3f", locale: Locale(identifier: "en_US_POSIX"), $0) } ?? ""
        for frame in parser.appendFrames(data) {
            switch frame {
            case .telemetry(let t):
                try flushOrdinary()
                let delta = previous.map { t.token &- $0.token }
                if let delta, delta != 1 { tokenDiscontinuities += 1 }
                let changed = previous?.state != t.state || previous?.faultCode != t.faultCode
                if t.state == .fault && t.faultCode != 0 {
                    if changed || (delta != nil && delta != 1 && delta != 0) {
                        events += 1
                        faultEvent = events
                        reasons[t.faultCode, default: 0] += 1
                    }
                } else {
                    faultEvent = nil
                }
                if changed {
                    stderrLine("token=\(t.token) state=\(t.state.rawValue) fault=\(t.faultCode) \(faultName(t.faultCode)) vm=\(t.batteryMV)mV pwm=\(t.pwmM1)/\(t.pwmM2)")
                }
                ordinaryCount += 1
                pending = Ordinary(frame: t, number: ordinaryCount, arrival: stamp, event: faultEvent)
                previous = t
                lastOrdinaryAt = now
            case .recoveryReport(let r):
                modeCount += 1
                let marker = r.directMode?.rawValue ?? 0
                observedModes.insert(marker)
                if latestMode?.directMode != r.directMode || latestMode == nil {
                    stderrLine("token=\(r.token) mode=\(marker) stage=\(r.stage.rawValue)")
                }
                latestMode = r
                try modes.write(contentsOf: csv([stamp, String(r.token), String(r.sequence), String(marker),
                    String(r.mode), String(r.stage.rawValue), String(r.result.rawValue), String(r.permissions)]))
            case .faultSample(let f):
                faultCount += 1
                let matched = previous.map(f.matches) == true
                if !matched { unmatchedFaultCount += 1 }
                let event = matched ? faultEvent.map(String.init) ?? "" : ""
                let row = [stamp, String(f.token), String(f.faultCode), event, matched ? "1" : "0"]
                    + modeFields(token: f.token)
                    + [String(f.sampleIndex), String(f.ageMS), String(f.rollCD), String(f.pitchCD),
                       String(f.gyroDPS10), String(f.encoderM1), String(f.encoderM2),
                       String(f.pwmM1), String(f.pwmM2)]
                try faults.write(contentsOf: csv(row))
            default:
                // All bytes, including diagnostic types outside the monitor's
                // selected CSV fields, are preserved in raw.bin.
                break
            }
        }
    }

    func finish(reason: String) throws {
        try flushOrdinary()
        for handle in [raw, telemetry, modes, faults] {
            try handle.synchronize()
            try handle.close()
        }
        let causes = reasons.sorted { lhs, rhs in
            lhs.value == rhs.value ? lhs.key < rhs.key : lhs.value > rhs.value
        }.map { "\($0.key):\(faultName($0.key))=\($0.value)" }.joined(separator: " ")
        let summary = """
        end=\(reason) raw_bytes=\(bytes) telemetry=\(ordinaryCount) token_discontinuities=\(tokenDiscontinuities)
        mode_frames=\(modeCount) modes=\(observedModes.sorted().map(String.init).joined(separator: ",")) fault_samples=\(faultCount) unmatched_fault_samples=\(unmatchedFaultCount)
        fault_events=\(events) reasons=\(causes.isEmpty ? "none_observed" : causes)
        command_writes=0
        """
        try Data((summary + "\n").utf8).write(to: folder.appendingPathComponent("summary.txt"), options: .withoutOverwriting)
        print(summary)
    }
}

@main
private struct BalanceMonitor {
    @MainActor
    static func main() async {
        if CommandLine.arguments.dropFirst().elementsEqual(["--help"]) {
            print(usage)
            return
        }
        do {
            let options = try Options(Array(CommandLine.arguments.dropFirst()))
            let capture = try Capture(folder: options.out)
            let reason: String
            switch options.mode {
            case .replay(let file):
                reason = replay(file, capture: capture)
            case .live(let name, let seconds):
                reason = await live(name, seconds: seconds, out: options.out, capture: capture)
            }
            try capture.finish(reason: reason)
            print("output=\(options.out.path)")
            if capture.failure != nil || capture.ordinaryCount == 0 { exit(3) }
        } catch {
            stderrLine(String(describing: error))
            stderrLine(usage)
            exit(2)
        }
    }

    @MainActor
    private static func replay(_ file: URL, capture: Capture) -> String {
        do {
            let input = try FileHandle(forReadingFrom: file)
            defer { try? input.close() }
            while let data = try input.read(upToCount: 4096), !data.isEmpty {
                // A binary replay has no host arrival timestamps.
                try capture.accept(data, arrival: nil, now: 0)
            }
            return "replay_complete"
        } catch {
            capture.failure = String(describing: error)
            stderrLine("replay failed: \(error)")
            return "replay_error"
        }
    }

    @MainActor
    private static func live(_ selector: String, seconds: TimeInterval, out: URL, capture: Capture) async -> String {
        let link = BalanceLink()
        link.refreshEndpoints()
        let candidates = link.endpoints.filter {
            $0.id.hasPrefix("classic:") && ($0.id == selector || $0.name == selector)
        }
        guard candidates.count == 1 else {
            let message = "No unique paired classic Bluetooth device matching \(selector)"
            capture.failure = message
            stderrLine(message)
            return "device_not_unique"
        }
        let endpoint = candidates[0]
        // Never take over an already connected Bluetooth device or open a
        // serial endpoint. The operator must explicitly select an idle SPP.
        let address = String(endpoint.id.dropFirst("classic:".count))
        let device = (IOBluetoothDevice.pairedDevices() as? [IOBluetoothDevice] ?? [])
            .first { $0.addressString == address }
        guard let device, !device.isConnected() else {
            let message = "Selected Bluetooth device is unavailable or already connected"
            capture.failure = message
            stderrLine(message)
            return "device_busy"
        }

        let start = ProcessInfo.processInfo.systemUptime
        let deadline = start + seconds
        var interrupted = false
        let signals = [SIGINT, SIGTERM].map { number -> DispatchSourceSignal in
            signal(number, SIG_IGN)
            let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
            source.setEventHandler { interrupted = true }
            source.resume()
            return source
        }
        defer {
            signals.forEach { $0.cancel() }
            signal(SIGINT, SIG_DFL)
            signal(SIGTERM, SIG_DFL)
            link.onBytes = nil
            link.disconnect()
        }
        link.onBytes = { data in
            guard capture.failure == nil else { return }
            let now = ProcessInfo.processInfo.systemUptime
            do {
                try capture.accept(data, arrival: now - start, now: now)
            } catch {
                capture.failure = String(describing: error)
                stderrLine("capture failed: \(error)")
            }
        }
        stderrLine("live read-only: \(endpoint.name) \(endpoint.id)")
        link.connect(endpoint)
        var observedStatus: BalanceLink.Status?
        var connectedAt: TimeInterval?
        let stopFile = out.appendingPathComponent("stop")
        while true {
            let now = ProcessInfo.processInfo.systemUptime
            if link.status != observedStatus {
                stderrLine("link=\(link.status)")
                observedStatus = link.status
                if link.status.isConnected { connectedAt = now }
            }
            if capture.failure != nil { return "capture_error" }
            if interrupted { return "signal" }
            if FileManager.default.fileExists(atPath: stopFile.path) { return "stop_file" }
            if case .failed(let message) = link.status {
                capture.failure = message
                return "link_failed"
            }
            if link.status == .disconnected {
                capture.failure = "Unexpected disconnection"
                return "link_disconnected"
            }
            if now >= deadline { return "duration_complete" }
            if let connectedAt, now - (capture.lastOrdinaryAt ?? connectedAt) >= 4 {
                capture.failure = "No valid ordinary telemetry for four seconds"
                stderrLine(capture.failure ?? "")
                return "telemetry_timeout"
            }
            do {
                try await Task.sleep(nanoseconds: 50_000_000)
            } catch {
                return "canceled"
            }
        }
    }
}
