import Darwin
import XCTest
@testable import Balance

final class RemoteModelTests: XCTestCase {
    private func makeTelemetryPacket(
        sequence: UInt8 = 1,
        token: UInt16 = 1,
        state: BalanceState = .balancing,
        faultCode: UInt8 = 0,
        batteryMV: UInt16 = 11350,
        angle: Int16 = 0,
        angularVelocity: Int16 = 0,
        encoderM1: Int16 = 0,
        encoderM2: Int16 = 0,
        pwmM1: Int16 = 0,
        pwmM2: Int16 = 0,
        config: BalanceConfig = .direct0327,
        calibrationProgress: UInt8 = 100,
        flags: UInt8 = 0x24
    ) -> Data {
        var raw = [UInt8](repeating: 0, count: 38)
        raw[0...3] = [0xa5, 0x5a, 0x01, 0x80]
        raw[4] = sequence
        raw[5] = (config.directions & 0x7f) | (config.isOfficial ? 0x80 : 0)
        raw[6] = UInt8(truncatingIfNeeded: token)
        raw[7] = UInt8(token >> 8)
        raw[8] = state.rawValue
        raw[9] = faultCode
        func putU16(_ value: UInt16, at offset: Int) {
            raw[offset] = UInt8(truncatingIfNeeded: value)
            raw[offset + 1] = UInt8(value >> 8)
        }
        func putI16(_ value: Int16, at offset: Int) {
            putU16(UInt16(bitPattern: value), at: offset)
        }
        putU16(batteryMV, at: 10)
        putI16(angle, at: 12)
        putI16(angularVelocity, at: 14)
        putI16(encoderM1, at: 16)
        putI16(encoderM2, at: 18)
        putI16(pwmM1, at: 20)
        putI16(pwmM2, at: 22)
        for (i, v) in config.values.enumerated() {
            putI16(v, at: 24 + 2 * i)
        }
        raw[34] = calibrationProgress
        raw[35] = flags
        let crc = BalanceWire.crc16(raw)
        return Data(raw + [UInt8(truncatingIfNeeded: crc), UInt8(crc >> 8)])
    }

    func testJoystickEightDirectionSectorsDeadzoneAndClamping() {
        // Deadzone (< 0.16) stays stopped
        XCTAssertEqual(DriveCommand.from(vector: .zero), .stop)
        XCTAssertEqual(DriveCommand.from(vector: DriveVector(forward: 0.10, turn: 0.10)), .stop)
        XCTAssertEqual(DriveCommand.from(vector: DriveVector(forward: -0.15, turn: 0.0)), .stop)
        XCTAssertEqual(DriveCommand.stop.wireASCII, "$0#")

        // All 8 directional sectors around the compass
        let sectors: [(Double, Double, DriveCommand, String)] = [
            (0.60, 0.00, .forward, "$1#"),
            (0.55, 0.55, .forwardRight, "$1,2#"),
            (0.00, 0.55, .right(fast: false), "$4#"),
            (0.00, 0.90, .right(fast: true), "$0,2#"),
            (-0.55, 0.55, .backwardRight, "$2,2#"),
            (-0.60, 0.00, .backward, "$2#"),
            (-0.55, -0.55, .backwardLeft, "$2,1#"),
            (0.00, -0.55, .left(fast: false), "$3#"),
            (0.00, -0.90, .left(fast: true), "$0,1#"),
            (0.55, -0.55, .forwardLeft, "$1,1#")
        ]
        for (fwd, trn, expected, ascii) in sectors {
            let cmd = DriveCommand.from(vector: DriveVector(forward: fwd, turn: trn))
            XCTAssertEqual(cmd, expected, "f=\(fwd), t=\(trn)")
            XCTAssertEqual(cmd.wireASCII, ascii)
            XCTAssertFalse(cmd.label.isEmpty)
        }

        // Fast-turn flag upgrades moderate pure turns while radialFast=false disables outer-ring auto-upgrade
        XCTAssertEqual(
            DriveCommand.from(vector: DriveVector(forward: 0, turn: -0.4), fastTurn: true),
            .left(fast: true)
        )
        XCTAssertEqual(
            DriveCommand.from(vector: DriveVector(forward: 0, turn: 1.0), fastTurn: false, radialFast: false),
            .right(fast: false)
        )
        XCTAssertEqual(
            DriveCommand.from(vector: DriveVector(forward: 0, turn: 1.0), fastTurn: true, radialFast: false),
            .right(fast: true)
        )
    }

    @MainActor
    func testWASDArrowKeysDiagonalsSpaceStopJoystickAndEmergencyStopOverPTY() async throws {
        var master: Int32 = -1
        var slave: Int32 = -1
        var path = [CChar](repeating: 0, count: 1024)
        try XCTSkipUnless(openpty(&master, &slave, &path, nil, nil) == 0, "PTY unavailable")
        defer {
            if master >= 0 { Darwin.close(master) }
            if slave >= 0 { Darwin.close(slave) }
        }
        XCTAssertEqual(fcntl(master, F_SETFL, O_NONBLOCK), 0)
        let endpoint = BalanceEndpoint.serial(path: String(cString: path))
        Darwin.close(slave)
        slave = -1

        var now = 10.0
        let link = BalanceLink(endpoints: [endpoint])
        let model = BalanceRemote(startTimer: false, autoConnectOnStart: false, clock: { now }, link: link)
        defer { link.disconnect() }

        func drainRaw() -> Data {
            var out = Data()
            var buf = [UInt8](repeating: 0, count: 512)
            while true {
                let n = buf.withUnsafeMutableBytes { Darwin.read(master, $0.baseAddress!, $0.count) }
                if n > 0 {
                    out.append(contentsOf: buf.prefix(n))
                } else {
                    break
                }
            }
            return out
        }

        func drainASCII() async throws -> String {
            try await Task.sleep(nanoseconds: 12_000_000)
            return String(decoding: drainRaw(), as: UTF8.self)
        }

        func assertASCII(_ expected: String, file: StaticString = #filePath, line: UInt = #line) async throws {
            let actual = try await drainASCII()
            XCTAssertEqual(actual, expected, file: file, line: line)
        }

        func waitConnected() async throws {
            for _ in 0..<100 {
                if model.connected { return }
                try await Task.sleep(nanoseconds: 5_000_000)
            }
            XCTFail("Failed to connect PTY")
        }

        // Unhandled key codes are ignored
        XCTAssertFalse(model.handleKey(99, pressed: true))

        model.toggleConnection()
        try await waitConnected()
        XCTAssertTrue(model.keepingAlive)
        try await assertASCII("$0#")

        // 1. WASD single keys + 250ms keepalive + key repeat suppression
        // W (13) -> $1#
        XCTAssertTrue(model.handleKey(13, pressed: true))
        XCTAssertEqual(model.activeCommand, .forward)
        try await assertASCII("$1#")
        // Repeated keyDown does not spam frames
        XCTAssertTrue(model.handleKey(13, pressed: true))
        try await assertASCII("")
        // 250 ms keepalive refreshes deadman timer while W remains held
        now += 0.26
        model.tick()
        try await assertASCII("$1#")

        // W + A (0) diagonal -> $1,1#
        XCTAssertTrue(model.handleKey(0, pressed: true))
        XCTAssertEqual(model.activeCommand, .forwardLeft)
        try await assertASCII("$1,1#")

        // Release A (back to W -> $1#), then press D (2): W + D diagonal -> $1,2#
        XCTAssertTrue(model.handleKey(0, pressed: false))
        XCTAssertEqual(model.activeCommand, .forward)
        try await assertASCII("$1#")
        XCTAssertTrue(model.handleKey(2, pressed: true))
        XCTAssertEqual(model.activeCommand, .forwardRight)
        try await assertASCII("$1,2#")

        // Space (49) immediate brake clears pressed keys and sends $0# + 80ms confirm $0#
        XCTAssertTrue(model.handleKey(49, pressed: true))
        XCTAssertTrue(model.pressedKeys.isEmpty)
        XCTAssertEqual(model.activeCommand, .stop)
        try await assertASCII("$0#")
        now += 0.09
        model.tick()
        try await assertASCII("$0#")

        // S (1) -> $2#, S + A -> $2,1#, S + D -> $2,2#
        XCTAssertTrue(model.handleKey(1, pressed: true))
        XCTAssertEqual(model.activeCommand, .backward)
        try await assertASCII("$2#")
        XCTAssertTrue(model.handleKey(0, pressed: true))
        XCTAssertEqual(model.activeCommand, .backwardLeft)
        try await assertASCII("$2,1#")
        XCTAssertTrue(model.handleKey(0, pressed: false))
        XCTAssertEqual(model.activeCommand, .backward)
        try await assertASCII("$2#")
        XCTAssertTrue(model.handleKey(2, pressed: true))
        XCTAssertEqual(model.activeCommand, .backwardRight)
        try await assertASCII("$2,2#")
        XCTAssertTrue(model.handleKey(1, pressed: false))
        XCTAssertTrue(model.handleKey(2, pressed: false))
        _ = try await drainASCII()
        now += 0.10
        model.tick()
        _ = try await drainASCII()

        // 2. Arrow keys (Up=126, Down=125, Left=123, Right=124) & fastTurnEnabled toggle
        XCTAssertTrue(model.handleKey(123, pressed: true)) // Left arrow
        XCTAssertEqual(model.activeCommand, .left(fast: false))
        try await assertASCII("$3#")
        model.fastTurnEnabled = true
        XCTAssertEqual(model.activeCommand, .left(fast: true))
        try await assertASCII("$0,1#")
        model.fastTurnEnabled = false
        XCTAssertEqual(model.activeCommand, .left(fast: false))
        try await assertASCII("$3#")
        XCTAssertTrue(model.handleKey(123, pressed: false))
        _ = try await drainASCII()
        now += 0.10
        model.tick()
        _ = try await drainASCII()

        // Right arrow (124) -> $4#, Up (126) + Right (124) -> $1,2#, Down (125) + Up (126) cancel -> Right $4#
        XCTAssertTrue(model.handleKey(124, pressed: true))
        XCTAssertEqual(model.activeCommand, .right(fast: false))
        try await assertASCII("$4#")
        XCTAssertTrue(model.handleKey(126, pressed: true))
        XCTAssertEqual(model.activeCommand, .forwardRight)
        try await assertASCII("$1,2#")
        XCTAssertTrue(model.handleKey(125, pressed: true))
        XCTAssertEqual(model.activeCommand, .right(fast: false))
        try await assertASCII("$4#")
        model.windowDidResignActive()
        XCTAssertEqual(model.activeCommand, .stop)
        XCTAssertTrue(model.pressedKeys.isEmpty)
        try await assertASCII("$0#")
        now += 0.10
        model.tick()
        _ = try await drainASCII()

        // 3. Press-and-hold D-Pad buttons
        model.setDirectionButton(DriveVector(forward: 1, turn: 0))
        XCTAssertEqual(model.activeCommand, .forward)
        try await assertASCII("$1#")
        model.setDirectionButton(nil)
        XCTAssertEqual(model.activeCommand, .stop)
        try await assertASCII("$0#")
        now += 0.10
        model.tick()
        _ = try await drainASCII()

        // 4. 2D Joystick 8-sector sweeps, deadzone, clamping, and release stop
        model.setJoystick(DriveVector(forward: 0.08, turn: -0.05)) // inside deadzone
        XCTAssertEqual(model.activeCommand, .stop)
        try await assertASCII("$0#")

        let joystickChecks: [(DriveVector, DriveCommand, String)] = [
            (DriveVector(forward: 0.7, turn: 0.0), .forward, "$1#"),
            (DriveVector(forward: 0.6, turn: 0.6), .forwardRight, "$1,2#"),
            (DriveVector(forward: 0.0, turn: 0.5), .right(fast: false), "$4#"),
            (DriveVector(forward: 0.0, turn: 1.5), .right(fast: true), "$0,2#"), // clamped to r=1.0
            (DriveVector(forward: -0.6, turn: 0.6), .backwardRight, "$2,2#"),
            (DriveVector(forward: -0.8, turn: 0.0), .backward, "$2#"),
            (DriveVector(forward: -0.6, turn: -0.6), .backwardLeft, "$2,1#"),
            (DriveVector(forward: 0.0, turn: -0.5), .left(fast: false), "$3#"),
            (DriveVector(forward: 0.0, turn: -0.92), .left(fast: true), "$0,1#"),
            (DriveVector(forward: 0.6, turn: -0.6), .forwardLeft, "$1,1#")
        ]
        for (vec, expectedCmd, expectedASCII) in joystickChecks {
            model.setJoystick(vec)
            XCTAssertLessThanOrEqual(model.requestedVector.magnitude, 1.000001)
            XCTAssertEqual(model.activeCommand, expectedCmd)
            try await assertASCII(expectedASCII)
        }

        model.releaseJoystick()
        XCTAssertEqual(model.activeCommand, .stop)
        XCTAssertEqual(model.requestedVector, .zero)
        try await assertASCII("$0#")
        now += 0.09
        model.tick()
        try await assertASCII("$0#")

        // 5. Emergency stop sends stopMotion "$0#" + urgent "$0#" + validated 20-byte emergencyStop frame
        model.emergencyStop()
        try await Task.sleep(nanoseconds: 15_000_000)
        let estopBytes = drainRaw()
        XCTAssertEqual(estopBytes.count, 6 + BalanceWire.commandLength)
        XCTAssertEqual(String(decoding: estopBytes.prefix(6), as: UTF8.self), "$0#$0#")
        let binaryCmd = [UInt8](estopBytes.dropFirst(6))
        XCTAssertTrue(binaryCmd.starts(with: [0xa5, 0x5a, 0x01, BalanceCommand.emergencyStop.rawValue]))
        XCTAssertEqual(
            BalanceWire.crc16(binaryCmd.prefix(18)),
            UInt16(binaryCmd[18]) | (UInt16(binaryCmd[19]) << 8)
        )
    }

    @MainActor
    func testLive10HzTelemetryParsingRollingHistoryAndStaleness() async throws {
        var master: Int32 = -1
        var slave: Int32 = -1
        var path = [CChar](repeating: 0, count: 1024)
        try XCTSkipUnless(openpty(&master, &slave, &path, nil, nil) == 0, "PTY unavailable")
        defer {
            if master >= 0 { Darwin.close(master) }
            if slave >= 0 { Darwin.close(slave) }
        }
        XCTAssertEqual(fcntl(master, F_SETFL, O_NONBLOCK), 0)
        let endpoint = BalanceEndpoint.serial(path: String(cString: path))
        Darwin.close(slave)
        slave = -1

        var now = 100.0
        let link = BalanceLink(endpoints: [endpoint])
        let model = BalanceRemote(startTimer: false, autoConnectOnStart: false, clock: { now }, link: link)
        defer { link.disconnect() }

        model.toggleConnection()
        for _ in 0..<100 {
            if model.connected { break }
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        XCTAssertTrue(model.connected)
        XCTAssertEqual(model.stateLabel, "已连接（可直接遥控）")

        // Stream 160 10Hz telemetry frames (16 seconds) -> history caps at 150 points (15s)
        for i in 1...160 {
            now += 0.10
            let pkt = makeTelemetryPacket(
                sequence: UInt8(truncatingIfNeeded: i),
                token: UInt16(i),
                state: .balancing,
                batteryMV: 11820,
                angle: Int16(i * 10 - 800),
                angularVelocity: -125,
                encoderM1: 24,
                encoderM2: -22,
                pwmM1: 310,
                pwmM2: -295
            )
            XCTAssertEqual(pkt.withUnsafeBytes { Darwin.write(master, $0.baseAddress!, $0.count) }, pkt.count)
            if i.isMultiple(of: 10) {
                try await Task.sleep(nanoseconds: 2_000_000)
            }
        }

        for _ in 0..<100 {
            if model.rxPackets == 160 { break }
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        XCTAssertTrue(model.isFresh)
        XCTAssertEqual(model.rxPackets, 160)
        XCTAssertEqual(model.history.count, 150)
        XCTAssertEqual(model.history.first?.id, 11)
        XCTAssertEqual(model.history.last?.id, 160)
        XCTAssertEqual(model.history.last?.degrees ?? 0, 8.0, accuracy: 0.001)
        XCTAssertEqual(model.telemetry?.batteryMV, 11820)
        XCTAssertEqual(model.telemetry?.angularVelocity, -125)
        XCTAssertEqual(model.telemetry?.encoderM1, 24)
        XCTAssertEqual(model.telemetry?.encoderM2, -22)
        XCTAssertEqual(model.telemetry?.pwmM1, 310)
        XCTAssertEqual(model.telemetry?.pwmM2, -295)
        XCTAssertEqual(model.stateLabel, "平衡运行中")
        XCTAssertEqual(model.linkLabel, "长连接 · 遥测实时")

        // Verify tilt-fall fault telemetry decoding
        let tiltPacket = makeTelemetryPacket(token: 161, state: .fault, faultCode: 4, batteryMV: 11800, angle: 4200)
        XCTAssertEqual(
            tiltPacket.withUnsafeBytes { Darwin.write(master, $0.baseAddress!, $0.count) },
            tiltPacket.count
        )
        for _ in 0..<100 {
            if model.rxPackets == 161 { break }
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        XCTAssertEqual(model.stateLabel, "已倾倒 · 扶正自动恢复")
        XCTAssertEqual(model.faultLabel, "车身倾倒 · 扶正自动恢复")

        // Verify 1.2s telemetry freshness timeout
        now += 1.3
        model.tick()
        XCTAssertFalse(model.isFresh)
        XCTAssertEqual(model.linkLabel, "长连接 · 已就绪")
    }

    @MainActor
    func testPersistentReconnectStateTransitionsAndCleanDisconnect() async throws {
        // Use a filesystem FIFO / symlinked PTY path so when the first PTY master closes (simulating
        // a radio link drop), swapping the symlink to a fresh PTY allows BalanceLink's background
        // reconnect task to automatically re-establish the connection!
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("balance-reconnect-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let linkPath = tempDir.appendingPathComponent("cu.BT04-A").path

        var master1: Int32 = -1
        var slave1: Int32 = -1
        var rawPath1 = [CChar](repeating: 0, count: 1024)
        try XCTSkipUnless(openpty(&master1, &slave1, &rawPath1, nil, nil) == 0, "PTY unavailable")
        defer {
            if master1 >= 0 { Darwin.close(master1) }
            if slave1 >= 0 { Darwin.close(slave1) }
        }
        XCTAssertEqual(fcntl(master1, F_SETFL, O_NONBLOCK), 0)
        try FileManager.default.createSymbolicLink(
            atPath: linkPath,
            withDestinationPath: String(cString: rawPath1)
        )
        Darwin.close(slave1)
        slave1 = -1

        let endpoint = BalanceEndpoint.serial(path: linkPath)
        let link = BalanceLink(endpoints: [endpoint], reconnectDelayNanoseconds: 60_000_000)
        let model = BalanceRemote(startTimer: false, autoConnectOnStart: false, link: link)
        defer { link.disconnect() }

        // 1. Connect persistently
        model.toggleConnection()
        for _ in 0..<100 {
            if model.connected { break }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        XCTAssertTrue(model.connected)
        XCTAssertTrue(model.keepingAlive)

        // Start moving forward before link drops
        XCTAssertTrue(model.handleKey(13, pressed: true))
        XCTAssertEqual(model.activeCommand, .forward)

        // 2. Simulate radio link drop by closing master1; model must enter .reconnecting and reset motion
        Darwin.close(master1)
        master1 = -1

        for _ in 0..<100 {
            if case .reconnecting = model.status { break }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        if case .reconnecting = model.status {
            // expected
        } else {
            XCTFail("Expected .reconnecting status after link drop, got \(model.status)")
        }
        XCTAssertTrue(model.connecting)
        XCTAssertTrue(model.keepingAlive)
        XCTAssertFalse(model.connected)
        XCTAssertEqual(model.activeCommand, .stop)
        XCTAssertTrue(model.pressedKeys.isEmpty)
        XCTAssertEqual(model.stateLabel, "重连中")
        XCTAssertEqual(model.linkLabel, "自动重连中…")

        // 3. Bring up second PTY at the same endpoint path -> background reconnect automatically recovers!
        var master2: Int32 = -1
        var slave2: Int32 = -1
        var rawPath2 = [CChar](repeating: 0, count: 1024)
        XCTAssertEqual(openpty(&master2, &slave2, &rawPath2, nil, nil), 0)
        defer {
            if master2 >= 0 { Darwin.close(master2) }
            if slave2 >= 0 { Darwin.close(slave2) }
        }
        XCTAssertEqual(fcntl(master2, F_SETFL, O_NONBLOCK), 0)
        try? FileManager.default.removeItem(atPath: linkPath)
        try FileManager.default.createSymbolicLink(
            atPath: linkPath,
            withDestinationPath: String(cString: rawPath2)
        )
        Darwin.close(slave2)
        slave2 = -1

        for _ in 0..<100 {
            if model.connected { break }
            try await Task.sleep(nanoseconds: 15_000_000)
        }
        XCTAssertTrue(model.connected)
        XCTAssertTrue(model.keepingAlive)
        try await Task.sleep(nanoseconds: 15_000_000)

        var buf = [UInt8](repeating: 0, count: 128)
        let n = buf.withUnsafeMutableBytes { Darwin.read(master2, $0.baseAddress!, $0.count) }
        XCTAssertGreaterThan(n, 0)
        XCTAssertEqual(String(decoding: buf.prefix(max(0, n)), as: UTF8.self), "$0#")

        // Immediate drive works again right after automatic reconnect
        XCTAssertTrue(model.handleKey(126, pressed: true))
        try await Task.sleep(nanoseconds: 15_000_000)
        let n2 = buf.withUnsafeMutableBytes { Darwin.read(master2, $0.baseAddress!, $0.count) }
        XCTAssertGreaterThan(n2, 0)
        XCTAssertEqual(String(decoding: buf.prefix(max(0, n2)), as: UTF8.self), "$1#")

        // 4. User-initiated disconnect stops background keepalive cleanly
        model.toggleConnection()
        XCTAssertEqual(model.status, .disconnected)
        XCTAssertFalse(model.connected)
        XCTAssertFalse(model.connecting)
        XCTAssertFalse(model.keepingAlive)
    }
}
