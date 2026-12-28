import Darwin
import XCTest
@testable import Balance

final class RemoteModelTests: XCTestCase {
    @MainActor
    func testUnconfirmedDirectionCannotDriveThePreviousConfiguration() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        model.setDemo(true)
        for _ in 0..<6 { time += 0.05; model.tick() }
        XCTAssertTrue(model.canJog)
        model.draft.directions ^= 1
        XCTAssertFalse(model.canJog)
        XCTAssertFalse(model.armAllowed)
        model.jog(wheel: 1, direction: 1)
        model.arm()
        XCTAssertNil(model.pendingAction)
        model.configurationFromVehicle()
        XCTAssertTrue(model.canJog)
        XCTAssertTrue(model.armAllowed)
    }

    @MainActor
    func testDelayedTelemetryStopsRepeatingDriveButDoesNotBlockEmergencyStop() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        func advance(_ ticks: Int) {
            for _ in 0..<ticks { time += 0.05; model.tick() }
        }
        model.setDemo(true)
        advance(6)
        model.arm()
        advance(2)
        XCTAssertTrue(model.canDrive)
        model.handleKey(13, pressed: true)
        advance(2)
        XCTAssertNotEqual(model.lastSentVector, .zero)
        time += 0.20
        model.tick()
        XCTAssertEqual(model.requestedVector, .zero)
        XCTAssertEqual(model.lastSentVector, .zero)
        XCTAssertFalse(model.canDrive)
        model.emergencyStop()
        advance(2)
        XCTAssertEqual(model.telemetry?.faultCode, 5)
    }

    @MainActor
    func testDemoStartsLockedAndRequiresFeedbackBeforeMotion() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        func advance(_ ticks: Int) {
            for _ in 0..<ticks {
                time += 0.05
                model.tick()
            }
        }

        XCTAssertFalse(model.connected)
        XCTAssertFalse(model.armAllowed)
        model.setDemo(true)
        XCTAssertEqual(model.telemetry?.state, .locked)
        XCTAssertFalse(model.canDrive)
        XCTAssertTrue(model.endpoints.isEmpty)
        advance(6)
        XCTAssertTrue(model.armAllowed)
        model.arm()
        XCTAssertFalse(model.canDrive)
        advance(2)
        XCTAssertTrue(model.canDrive)

        XCTAssertTrue(model.handleKey(13, pressed: true)) // W
        advance(2)
        XCTAssertEqual(model.lastSentVector.forward, 0.35, accuracy: 0.001)
        XCTAssertGreaterThan(model.telemetry?.encoderM1 ?? 0, 0)
        model.handleKey(13, pressed: false)
        XCTAssertEqual(model.lastSentVector, .zero)

        // A selection change destroys the driving session. No actual endpoint
        // has been discovered, opened or sent any data during the simulation.
        model.setDemo(false)
        XCTAssertFalse(model.connected)
        XCTAssertFalse(model.motionPermit)
        XCTAssertFalse(model.isFresh)
        XCTAssertNil(model.telemetry)
        XCTAssertEqual(model.requestedVector, .zero)
    }

    @MainActor
    func testFocusLossClearsInputsAndRejectsHeldKeyRepeats() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        func advance(_ ticks: Int) {
            for _ in 0..<ticks {
                time += 0.05
                model.tick()
            }
        }
        model.setDemo(true)
        advance(6)
        model.arm()
        advance(2)
        XCTAssertTrue(model.canDrive)

        model.handleKey(13, pressed: true)
        model.handleKey(2, pressed: true)
        advance(1)
        XCTAssertGreaterThan(model.lastSentVector.forward, 0)
        XCTAssertGreaterThan(model.lastSentVector.turn, 0)
        model.setActive(false)
        XCTAssertEqual(model.requestedVector, .zero)
        XCTAssertEqual(model.lastSentVector, .zero)
        model.setActive(true)
        model.handleKey(13, pressed: true, repeatEvent: true)
        model.handleKey(2, pressed: true, repeatEvent: true)
        XCTAssertEqual(model.commandVector, .zero)

        model.setJoystick(DriveVector(forward: 0.5, turn: -0.2))
        advance(1)
        model.setActive(false)
        model.setActive(true)
        model.setJoystick(DriveVector(forward: 0.9, turn: -0.5))
        XCTAssertEqual(model.commandVector, .zero)
        model.releaseJoystick()
        model.setJoystick(DriveVector(forward: 0.6, turn: 0.1))
        XCTAssertNotEqual(model.commandVector, .zero)
        model.releaseJoystick()
        XCTAssertEqual(model.lastSentVector, .zero)
        XCTAssertTrue(model.handleKey(49, pressed: true, repeatEvent: true))
    }

    @MainActor
    func testConfigurationAndEmergencyStateRequireTelemetry() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        func advance(_ ticks: Int) {
            for _ in 0..<ticks {
                time += 0.05
                model.tick()
            }
        }
        model.setDemo(true)
        advance(6)
        model.draft.angleKp = 72
        model.applyConfiguration()
        XCTAssertTrue(model.configDirty)
        advance(2)
        XCTAssertEqual(model.telemetry?.config.angleKp, 72)
        XCTAssertFalse(model.configDirty)

        advance(3)
        model.jog(wheel: 1, direction: 1)
        advance(2)
        XCTAssertEqual(model.telemetry?.state, .jogging)
        XCTAssertNotEqual(model.telemetry?.pwmM1, 0)
        advance(3)
        XCTAssertEqual(model.telemetry?.state, .locked)

        advance(4)
        model.arm()
        advance(2)
        model.setJoystick(DriveVector(forward: 1))
        advance(1)
        model.emergencyStop()
        XCTAssertFalse(model.canDrive)
        XCTAssertEqual(model.requestedVector, .zero)
        advance(3)
        XCTAssertEqual(model.telemetry?.state, .fault)
        XCTAssertEqual(model.telemetry?.faultCode, 5)
        XCTAssertEqual(model.telemetry?.pwmM1, 0)
        XCTAssertFalse(model.armAllowed)

        model.disarm()
        advance(5)
        XCTAssertEqual(model.telemetry?.state, .fault)
        model.recalibrate()
        advance(2)
        XCTAssertEqual(model.telemetry?.state, .calibrating)
        advance(25)
        XCTAssertEqual(model.telemetry?.state, .locked)
    }

    @MainActor
    func testFocusLossCancelsUnsentArm() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        model.setDemo(true)
        for _ in 0..<6 { time += 0.05; model.tick() }
        XCTAssertTrue(model.armAllowed)
        model.arm()
        model.setActive(false)
        for _ in 0..<6 { time += 0.05; model.tick() }
        XCTAssertEqual(model.telemetry?.state, .locked)
        XCTAssertNil(model.pendingAction)
        XCTAssertFalse(model.canDrive)
    }
    @MainActor
    func testPresetModesStaySeparateAndLoadedDraftSurvivesTelemetry() {
        let domain = "balance-test-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: domain)!
        defer { defaults.removePersistentDomain(forName: domain) }
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time }, preferences: defaults)
        func advance(_ ticks: Int) {
            for _ in 0..<ticks {
                time += 0.05
                model.tick()
            }
        }
        model.draft.zeroAngle = 50
        model.savePreset()
        XCTAssertTrue(model.hasPreset)
        model.setDemo(true)
        XCTAssertFalse(model.hasPreset)
        advance(6)
        model.draft.zeroAngle = -100
        model.savePreset()
        model.configurationFromVehicle()
        XCTAssertEqual(model.draft.zeroAngle, 0)
        model.loadPreset()
        XCTAssertFalse(model.followingVehicleConfig)
        advance(8)
        XCTAssertEqual(model.draft.zeroAngle, -100)
        XCTAssertEqual(model.telemetry?.config.zeroAngle, 0)
        XCTAssertTrue(model.configDirty)
        model.applyConfiguration()
        advance(2)
        XCTAssertEqual(model.telemetry?.config.zeroAngle, -100)
        XCTAssertTrue(model.followingVehicleConfig)
        model.setDemo(false)
        XCTAssertTrue(model.hasPreset)
        model.loadPreset()
        XCTAssertEqual(model.draft.zeroAngle, 50)
        XCTAssertFalse(model.connected)
        XCTAssertNil(model.telemetry)
    }

    @MainActor
    func testInvalidPresetCannotLoadOrBecomeConfiguration() {
        let domain = "balance-test-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: domain)!
        defer { defaults.removePersistentDomain(forName: domain) }
        defaults.set([65, 350, 5, 30, 0, 128], forKey: "balance.config.v1.vehicle")
        let model = BalanceRemote(startTimer: false, preferences: defaults)
        XCTAssertFalse(model.hasPreset)
        model.loadPreset()
        XCTAssertEqual(model.draft, BalanceConfig())
        XCTAssertTrue(model.noticeIsError)
        model.draft.angleKp = -1
        model.savePreset()
        XCTAssertFalse(model.hasPreset)
        XCTAssertTrue(model.noticeIsError)
    }

    @MainActor
    func testDemoJogUses120PermillePulseAndOneSecondCooldown() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        func advance(_ ticks: Int) {
            for _ in 0..<ticks {
                time += 0.05
                model.tick()
            }
        }
        model.setDemo(true)
        advance(6)
        XCTAssertTrue(model.canJog)
        model.jog(wheel: 1, direction: -1)
        advance(2)
        XCTAssertEqual(model.telemetry?.state, .jogging)
        XCTAssertEqual(model.telemetry?.pwmM1, 120)
        advance(4)
        XCTAssertEqual(model.telemetry?.state, .locked)
        XCTAssertEqual(model.telemetry?.pwmM1, 0)
        XCTAssertFalse(model.canJog)
        advance(16)
        XCTAssertTrue(model.canJog)
    }

    @MainActor
    func testStartJogOptInReportAndTwoSecondCooldown() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        func advance(_ ticks: Int) {
            for _ in 0..<ticks { time += 0.05; model.tick() }
        }
        XCTAssertEqual(model.jogMode, .normal)
        model.setJogMode(.startTest)
        XCTAssertEqual(model.jogMode, .normal)
        model.setDemo(true)
        advance(6)
        XCTAssertTrue(model.supportsStartJog)
        XCTAssertTrue(model.canJog)
        model.setJogMode(.startTest)
        XCTAssertEqual(model.jogMode, .startTest)
        model.jog(wheel: 1, direction: 1, mode: .normal) // stale confirmation
        advance(2)
        XCTAssertEqual(model.telemetry?.state, .locked)
        XCTAssertNil(model.lastJogReport)
        model.jog(wheel: 1, direction: 1, mode: .startTest)
        advance(2)
        XCTAssertEqual(model.telemetry?.state, .jogging)
        XCTAssertEqual(model.telemetry?.pwmM1, -240)
        XCTAssertEqual(model.telemetry?.pwmM2, 0)
        advance(4)
        XCTAssertEqual(model.telemetry?.state, .locked)
        XCTAssertEqual(model.lastJogReport?.durationMS, 150)
        XCTAssertEqual(model.lastJogReport?.target, -240)
        XCTAssertEqual(model.lastJogReport?.wheel, 1)
        XCTAssertFalse(model.canDrive)
        model.setJogMode(.normal)
        XCTAssertFalse(model.canJog)
        advance(36)
        XCTAssertTrue(model.canJog)
        model.setJogMode(.startTest)
        model.selectedID = "changed-target"
        XCTAssertEqual(model.jogMode, .normal)
        XCTAssertNil(model.lastJogReport)
        model.setJogMode(.startTest)
        model.setDemo(false)
        XCTAssertEqual(model.jogMode, .normal)
        XCTAssertNil(model.lastJogReport)
        XCTAssertFalse(model.canDrive)
    }

    @MainActor
    func testThreeSecondObservationReceivesPairedReportsAndSixSecondCooldown() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        func advance(_ ticks: Int) {
            for _ in 0..<ticks { time += 0.05; model.tick() }
        }
        model.setJogMode(.observation)
        XCTAssertEqual(model.jogMode, .normal)
        model.setDemo(true)
        advance(6)
        XCTAssertTrue(model.supportsObservationJog)
        XCTAssertEqual(model.telemetry?.config.directions, 0x4b)
        model.setJogMode(.observation)
        model.jog(wheel: 2, direction: 1, mode: .observation)
        advance(2)
        XCTAssertEqual(model.telemetry?.state, .jogging)
        XCTAssertEqual(model.telemetry?.pwmM2, -240)
        XCTAssertEqual(model.telemetry?.pwmM1, 0)
        XCTAssertEqual(model.lastSentVector, .zero)
        advance(54)
        XCTAssertEqual(model.telemetry?.state, .jogging)
        XCTAssertNil(model.lastObservationReport)
        XCTAssertEqual(model.lastSentVector, .zero)
        advance(8)
        XCTAssertEqual(model.telemetry?.state, .locked)
        XCTAssertEqual(model.lastJogReport?.durationMS, 3000)
        XCTAssertEqual(model.lastObservationReport?.durationMS, 3000)
        XCTAssertEqual(model.lastObservationReport?.sequence, model.lastJogReport?.sequence)
        XCTAssertEqual(model.lastObservationReport?.wheel, 2)
        XCTAssertFalse(model.canDrive)
        model.setJogMode(.normal)
        XCTAssertFalse(model.canJog)
        advance(60)
        XCTAssertTrue(model.canJog)
    }

    @MainActor
    func testObservationFocusLossCutsPulseAndDoesNotRetry() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        func advance(_ ticks: Int) {
            for _ in 0..<ticks { time += 0.05; model.tick() }
        }
        model.setDemo(true)
        advance(6)
        model.setJogMode(.observation)
        model.jog(wheel: 1, direction: 1)
        advance(8)
        XCTAssertEqual(model.telemetry?.state, .jogging)
        model.setActive(false)
        advance(2)
        XCTAssertEqual(model.telemetry?.state, .locked)
        XCTAssertEqual(model.telemetry?.pwmM1, 0)
        XCTAssertEqual(model.lastJogReport?.expiredNormally, false)
        XCTAssertLessThan(model.lastObservationReport?.durationMS ?? 3000, 3000)
        model.setActive(true)
        advance(80)
        XCTAssertEqual(model.telemetry?.state, .locked)
        XCTAssertFalse(model.canDrive)
        model.setDemo(false)
        XCTAssertEqual(model.jogMode, .normal)
        XCTAssertNil(model.lastObservationReport)
    }

    @MainActor
    func testAngleKiPresetMigrationAndConfigurationReadback() {
        let domain = "balance-test-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: domain)!
        defer { defaults.removePersistentDomain(forName: domain) }
        let oldPreset: [Int] = [70, 350, 5, 30, -20, 0x4b]
        defaults.set(oldPreset, forKey: "balance.config.v1.demo")
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time }, preferences: defaults)
        func advance(_ ticks: Int) {
            for _ in 0..<ticks { time += 0.05; model.tick() }
        }
        model.setDemo(true)
        advance(6)
        XCTAssertTrue(model.supportsAngleKi)
        XCTAssertEqual(model.telemetry?.config.angleKi, 4)
        model.loadPreset()
        XCTAssertEqual(model.draft.angleKi, 0, "legacy presets keep their previous PD behavior")
        XCTAssertEqual(model.draft.angleKp, 70)
        XCTAssertEqual(model.telemetry?.config.angleKi, 4)
        XCTAssertTrue(model.configDirty)
        model.applyConfiguration()
        advance(2)
        XCTAssertEqual(model.telemetry?.config.angleKi, 0)
        XCTAssertTrue(model.telemetry?.supportsAngleKi == true, "zero gain is still supported")
        XCTAssertFalse(model.configDirty)
        XCTAssertNil(model.pendingAction)

        model.draft.angleKi = 12
        model.savePreset()
        XCTAssertEqual(defaults.array(forKey: "balance.config.v1.demo") as? [Int], oldPreset + [12])
        model.configurationFromVehicle()
        XCTAssertEqual(model.draft.angleKi, 0)
        model.loadPreset()
        XCTAssertEqual(model.draft.angleKi, 12)
        advance(4)
        XCTAssertEqual(model.telemetry?.config.angleKi, 0)
        XCTAssertTrue(model.configDirty)
        model.applyConfiguration()
        advance(2)
        XCTAssertEqual(model.telemetry?.config.angleKi, 12)
        XCTAssertNil(model.pendingAction)
        model.loadDefaultConfiguration()
        XCTAssertEqual(model.draft.angleKi, 4)
        XCTAssertTrue(model.configDirty)
    }

    @MainActor
    func testRecoveryCannotRunInDisconnectedOrDemoMode() {
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time })
        for mode in RecoveryMode.allCases {
            XCTAssertFalse(model.canRecover(mode))
            model.recover(mode)
            XCTAssertNil(model.pendingAction)
        }
        model.setDemo(true)
        for _ in 0..<10 { time += 0.05; model.tick() }
        model.setPage(.recovery)
        XCTAssertTrue(model.canTune)
        XCTAssertFalse(model.recoveryCapabilityFresh)
        for mode in RecoveryMode.allCases {
            XCTAssertFalse(model.canRecover(mode))
            model.recover(mode)
            XCTAssertNil(model.pendingAction)
        }
        XCTAssertEqual(model.telemetry?.state, .locked)
        XCTAssertEqual(model.lastSentVector, .zero)
        XCTAssertNil(model.currentRecoveryReport)
        XCTAssertNil(model.currentRecoveryDiagnostics)
        XCTAssertFalse(model.canDrive)
        model.setPage(.drive)
        XCTAssertTrue(model.armAllowed)
    }

    @MainActor
    func testAutomaticBalanceModelTakesOverOnlyAfterNewNeutralAndReleasedControls() async throws {
        var master: Int32 = -1
        var slave: Int32 = -1
        var path = [CChar](repeating: 0, count: 1024)
        try XCTSkipUnless(openpty(&master, &slave, &path, nil, nil) == 0, "PTY unavailable")
        defer { if master >= 0 { Darwin.close(master) } }
        let endpoint = BalanceEndpoint.serial(path: String(cString: path))
        Darwin.close(slave)
        XCTAssertEqual(fcntl(master, F_SETFL, O_NONBLOCK), 0)
        let link = BalanceLink(endpoints: [endpoint])
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time }, link: link)
        defer { link.disconnect() }

        func until(_ label: String, _ predicate: () -> Bool) async throws {
            for _ in 0..<100 {
                if predicate() { return }
                try await Task.sleep(nanoseconds: 5_000_000)
            }
            XCTFail("PTY deadline: \(label)")
            throw CancellationError()
        }
        var token: UInt16 = 40
        var accepted: UInt8 = 8
        func frame(_ bytes: [UInt8]) -> Data {
            let crc = BalanceWire.crc16(bytes)
            return Data(bytes + [UInt8(truncatingIfNeeded: crc), UInt8(crc >> 8)])
        }
        func publish(mode: UInt8 = 4, state: UInt8 = 2, fault: UInt8 = 0,
                     capability: Bool = true, faultTrace: Bool = false,
                     heartbeat: Bool = true) async throws {
            token &+= 1
            var ordinary = [UInt8](repeating: 0, count: 38)
            ordinary[0...5] = [0xa5, 0x5a, 1, 0x80, accepted, 0x88]
            ordinary[6] = UInt8(truncatingIfNeeded: token)
            ordinary[7] = UInt8(token >> 8)
            ordinary[8] = state
            ordinary[9] = fault
            ordinary[10...11] = [0x56, 0x2c] // 11350 mV
            for (index, value) in BalanceConfig.direct0327.values.enumerated() {
                let bits = UInt16(bitPattern: value)
                ordinary[24 + 2 * index] = UInt8(truncatingIfNeeded: bits)
                ordinary[25 + 2 * index] = UInt8(bits >> 8)
            }
            ordinary[34] = 5 // cold automatic closed-loop runs before static progress reaches 100
            ordinary[35] = heartbeat && mode != 5 ? 0x24 : 0x20 // fresh drive sync + Ki slot 1 (0)
            var side = [UInt8](repeating: 0, count: 22)
            side[0...3] = [0xa5, 0x5a, 1, 0x83]
            side[6] = ordinary[6]
            side[7] = ordinary[7]
            side[11] = mode
            var data = frame(ordinary)
            if capability { data += frame(side) }
            if faultTrace {
                var trace = [UInt8](repeating: 0, count: 22)
                trace[0...4] = [0xa5, 0x5a, 1, 0x85, fault]
                trace[6...7] = ordinary[6...7]
                data += frame(trace)
            }
            let bytes = data
            XCTAssertEqual(bytes.withUnsafeBytes { Darwin.write(master, $0.baseAddress!, $0.count) }, bytes.count)
            try await until("telemetry and capability") {
                model.telemetry?.token == token &&
                    (!capability || model.recoveryReport?.token == token) &&
                    (!faultTrace || !model.faultSamples.isEmpty)
            }
        }
        func readCommand() async throws -> Data {
            var raw = Data()
            try await until("command") {
                var bytes = [UInt8](repeating: 0, count: 64)
                let n = bytes.withUnsafeMutableBytes { Darwin.read(master, $0.baseAddress!, $0.count) }
                if n > 0 { raw.append(contentsOf: bytes.prefix(n)) }
                return raw.count >= 20
            }
            XCTAssertEqual(raw.count, 20)
            return raw
        }
        func step(acknowledge: Bool = true, neutral: Bool = true,
                  mode: UInt8 = 4, state: UInt8 = 2, fault: UInt8 = 0,
                  heartbeat: Bool = true) async throws {
            time += 0.05
            model.tick()
            let command = try await readCommand()
            XCTAssertEqual(command[3], BalanceCommand.drive.rawValue)
            if neutral { XCTAssertTrue(command[8..<18].allSatisfy { $0 == 0 }) }
            if acknowledge { accepted = command[4] }
            try await publish(mode: mode, state: state, fault: fault, heartbeat: heartbeat)
        }

        link.connect(endpoint)
        try await until("connection") { model.connected }
        try await publish(heartbeat: false)
        XCTAssertEqual(model.directMode, .automaticBalancing)
        XCTAssertTrue(model.automaticBalanceRunning)
        XCTAssertEqual(model.startBalanceButtonTitle, "自动闭环运行")
        XCTAssertEqual(model.telemetry?.calibrationProgress, 5)
        XCTAssertFalse(model.canStartBalance)
        XCTAssertFalse(model.canDrive)
        model.handleKey(13, pressed: true)
        model.setJoystick(.init(forward: 1))
        for _ in 0..<6 { try await step(acknowledge: false, heartbeat: false) }
        XCTAssertFalse(model.canDrive, "local sends alone do not acknowledge neutral")
        for _ in 0..<6 { try await step() }
        XCTAssertFalse(model.canDrive, "held controls prevent takeover")
        model.handleKey(13, pressed: false)
        model.releaseJoystick()
        try await step()
        XCTAssertTrue(model.canDrive)
        XCTAssertEqual(model.requestedVector, .zero)

        // A complete pickup can finish between ordinary telemetry frames.
        // Mode 4 and contiguous tokens remain unchanged, but the new MCU
        // heartbeat bit stays false until it has requalified zero commands.
        model.handleKey(13, pressed: true)
        model.handleKey(1, pressed: true)
        XCTAssertEqual(model.requestedVector, .zero)
        model.setJoystick(.zero)
        try await step()
        XCTAssertTrue(model.canDrive)
        try await publish(capability: false, heartbeat: false)
        XCTAssertEqual(model.directMode, .automaticBalancing)
        XCTAssertFalse(model.canDrive, "one invalid heartbeat must revoke old controls")
        for _ in 0..<4 { try await step(heartbeat: false) }
        for _ in 0..<6 { try await step() }
        XCTAssertFalse(model.canDrive, "zero from an old gesture is not a new release")
        model.handleKey(13, pressed: false)
        model.handleKey(1, pressed: false)
        model.releaseJoystick()
        try await step()
        XCTAssertTrue(model.canDrive)

        XCTAssertTrue(model.handleKey(13, pressed: true))
        try await step(neutral: false)
        XCTAssertGreaterThan(model.lastSentVector.forward, 0)

        // A tilt frame can precede the mode marker. It invalidates motion
        // immediately, and the fault replay remains visible during recovery.
        try await publish(mode: 5, state: 3, fault: 4, capability: false)
        XCTAssertFalse(model.canDrive)
        XCTAssertEqual(model.requestedVector, .zero)
        XCTAssertEqual(model.automaticRecoveryWarning, "已停转 · 扶正可能自动出力")
        try await publish(mode: 5, state: 3, fault: 4, faultTrace: true)
        XCTAssertEqual(model.directMode, .automaticRecovering)
        XCTAssertEqual(model.stateLabel, "已停转 · 扶正会自动出力")
        XCTAssertEqual(model.balanceStartHint, "已停转 · 扶正会自动出力")
        XCTAssertFalse(model.canStartBalance)
        XCTAssertFalse(model.canRecalibrate)
        XCTAssertFalse(model.canDrive)
        XCTAssertEqual(model.faultSamples.first?.faultCode, 4)
        model.setJoystick(.init(forward: 1))
        for _ in 0..<6 {
            try await step(mode: 5, state: 3, fault: 4)
        }
        XCTAssertFalse(model.canDrive)

        // A recovery marker is followed by an automatic balancing marker.
        // Neutral writes during recovery cannot satisfy the new handshake.
        try await publish()
        XCTAssertFalse(model.canDrive)
        XCTAssertEqual(model.requestedVector, .zero)
        XCTAssertTrue(model.faultSamples.isEmpty)
        for _ in 0..<6 {
            model.handleKey(13, pressed: true, repeatEvent: true)
            try await step()
        }
        XCTAssertFalse(model.canDrive, "held inputs from before the fault must be released")
        model.handleKey(13, pressed: false)
        model.releaseJoystick()
        try await step()
        XCTAssertTrue(model.canDrive)
        XCTAssertEqual(model.requestedVector, .zero)
        XCTAssertTrue(model.handleKey(13, pressed: true))
        try await step(neutral: false)
        XCTAssertGreaterThan(model.lastSentVector.forward, 0)
        model.handleKey(13, pressed: false)
        let centered = try await readCommand()
        XCTAssertTrue(centered[8..<18].allSatisfy { $0 == 0 })
        accepted = centered[4]
        try await publish()

        // Saturation has the same recoverable mode. Lock is an urgent
        // explicit command, so zero-PWM fault frames cannot acknowledge it.
        try await publish(mode: 5, state: 3, fault: 7)
        XCTAssertEqual(model.automaticRecoveryWarning, "已停转 · 扶正会自动出力")
        model.disarm()
        model.toggleConnection()
        XCTAssertTrue(model.connected, "active disconnect must allow the urgent write to drain")
        XCTAssertFalse(model.canDrive)
        time += 0.10
        model.tick()
        XCTAssertTrue(model.connected)
        let lock = try await readCommand()
        XCTAssertEqual(lock[3], BalanceCommand.disarm.rawValue)
        accepted = lock[4]
        try await publish(mode: 5, state: 3, fault: 7)
        XCTAssertEqual(model.pendingAction, .disarm)
        XCTAssertFalse(model.canDrive)
        try await publish(mode: 2, state: 3, fault: 7)
        try await publish(mode: 2, state: 3, fault: 7)
        XCTAssertNil(model.pendingAction)
        XCTAssertNil(model.automaticRecoveryWarning)
        XCTAssertEqual(model.stateLabel, "故障锁定")
        XCTAssertFalse(model.canDrive)
        model.tick()
        XCTAssertFalse(model.connected)
        XCTAssertEqual(model.notice, "车端已确认停机，连接已断开。")
        XCTAssertFalse(model.noticeIsError)

        link.connect(endpoint)
        try await until("reconnection") { model.connected }
        try await publish()
        XCTAssertFalse(model.canDrive)
        XCTAssertEqual(model.requestedVector, .zero)
        for _ in 0..<6 { try await step() }
        XCTAssertTrue(model.canDrive)
        try await publish(mode: 5, state: 3, fault: 4)
        model.emergencyStop()
        let stop = try await readCommand()
        XCTAssertEqual(stop[3], BalanceCommand.emergencyStop.rawValue)
        XCTAssertFalse(model.canDrive)
        // A still-balancing status before the urgent stop is acknowledged
        // cannot grant a new automatic driving permit.
        accepted = stop[4]
        try await publish()
        XCTAssertFalse(model.canDrive)
        try await publish(mode: 2, state: 3, fault: 5)
        XCTAssertNil(model.automaticRecoveryWarning)
        XCTAssertEqual(model.stateLabel, "故障锁定")
        XCTAssertFalse(model.canDrive)

        // A new connection can send an urgent stop before the first neutral
        // heartbeats, even with incomplete static calibration.
        link.disconnect()
        link.connect(endpoint)
        try await until("new cold connection") { model.connected }
        try await publish()
        XCTAssertFalse(model.canDrive)
        model.emergencyStop()
        model.toggleConnection()
        XCTAssertTrue(model.connected)
        let earlyStop = try await readCommand()
        XCTAssertEqual(earlyStop[3], BalanceCommand.emergencyStop.rawValue)

        // No controller ACK: the bounded disconnect is allowed to finish,
        // but must retain a warning and must not claim the vehicle stopped.
        time += 0.64
        model.tick()
        XCTAssertTrue(model.connected)
        time += 0.02
        model.tick()
        XCTAssertFalse(model.connected)
        XCTAssertTrue(model.noticeIsError)
        XCTAssertTrue(model.notice.contains("急停未获车端确认"))
        XCTAssertFalse(model.notice.contains("车端已确认停机"))

        // A fast reconnect to a still-running controller does not silently
        // erase the unresolved emergency stop or re-enable remote driving.
        link.connect(endpoint)
        try await until("reconnection after unconfirmed stop") { model.connected }
        try await publish(heartbeat: false)
        for _ in 0..<6 { try await step() }
        XCTAssertFalse(model.canDrive)
        model.disarm()
        let physicalLossLock = try await readCommand()
        XCTAssertEqual(physicalLossLock[3], BalanceCommand.disarm.rawValue)
        Darwin.close(master)
        master = -1
        try await until("physical transport failure") {
            if case .failed = model.status { return true }
            return false
        }
        XCTAssertFalse(model.connected)
        XCTAssertFalse(model.canDrive)
        XCTAssertTrue(model.noticeIsError)
        XCTAssertTrue(model.notice.contains("解除使能未获车端确认"))
        XCTAssertTrue(model.notice.contains("小车仍可能自动出力"))
        XCTAssertFalse(model.notice.contains("车端已确认停机"))
    }

    func testFaultTraceZeroEvidenceRequiresAdjacentSamples() {
        func sample(_ index: UInt8, _ roll: Int16) -> BalanceFaultSample {
            BalanceFaultSample(faultCode: 4, sampleIndex: index, token: 1, rollCD: roll,
                               pitchCD: 0, gyroDPS10: 0, encoderM1: 0, encoderM2: 0, pwmM1: 0, pwmM2: 0)
        }
        XCTAssertEqual(FaultZeroEvidence.inspect([sample(0, 120), sample(1, 80)], zeroAngle: 100), .crossed)
        XCTAssertEqual(FaultZeroEvidence.inspect([sample(0, 120), sample(2, 80)], zeroAngle: 100), .unconfirmed)
        XCTAssertEqual(FaultZeroEvidence.inspect([sample(0, 120), sample(1, 100), sample(2, 80)],
                                                zeroAngle: 100), .crossed)
        XCTAssertEqual(FaultZeroEvidence.inspect([sample(0, 120), sample(1, 100), sample(2, 130)],
                                                zeroAngle: 100), .observedZero)
        XCTAssertEqual(FaultZeroEvidence.inspect([sample(0, -120), sample(1, -80)], zeroAngle: 0), .unconfirmed)
    }

    @MainActor
    func testFaultReplayAssociatesWithLiveFaultOnlyAndClears() async throws {
        var master: Int32 = -1
        var slave: Int32 = -1
        var path = [CChar](repeating: 0, count: 1024)
        try XCTSkipUnless(openpty(&master, &slave, &path, nil, nil) == 0, "PTY unavailable")
        defer { Darwin.close(master) }
        let endpoint = BalanceEndpoint.serial(path: String(cString: path))
        Darwin.close(slave)
        let link = BalanceLink(endpoints: [endpoint])
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time }, link: link)
        defer { link.disconnect() }

        func until(_ label: String, _ predicate: () -> Bool) async throws {
            for _ in 0..<100 {
                if predicate() { return }
                try await Task.sleep(nanoseconds: 5_000_000)
            }
            XCTFail("PTY deadline: \(label)")
            throw CancellationError()
        }
        let modelReceive = try XCTUnwrap(link.onBytes)
        var delivered = 0
        link.onBytes = { data in
            modelReceive(data)
            delivered += data.count
        }
        func send(_ bytes: Data) async throws {
            let target = delivered + bytes.count
            XCTAssertEqual(bytes.withUnsafeBytes { Darwin.write(master, $0.baseAddress!, $0.count) }, bytes.count)
            try await until("fault frames received") { delivered == target }
        }
        func frame(_ raw: [UInt8]) -> Data {
            let crc = BalanceWire.crc16(raw)
            return Data(raw + [UInt8(truncatingIfNeeded: crc), UInt8(crc >> 8)])
        }
        func ordinary(_ token: UInt16, state: UInt8 = 3, code: UInt8 = 4) -> Data {
            var raw = [UInt8](repeating: 0, count: 38)
            raw[0...5] = [0xa5, 0x5a, 1, 0x80, 2, 0x88]
            raw[6] = UInt8(truncatingIfNeeded: token)
            raw[7] = UInt8(token >> 8)
            raw[8] = state
            raw[9] = code
            raw[10...11] = [0x56, 0x2c]
            for (index, value) in BalanceConfig.direct0327.values.enumerated() {
                let bits = UInt16(bitPattern: value)
                raw[24 + 2 * index] = UInt8(truncatingIfNeeded: bits)
                raw[25 + 2 * index] = UInt8(bits >> 8)
            }
            raw[34] = 100
            raw[35] = 0x20
            return frame(raw)
        }
        func sample(_ token: UInt16, index: UInt8 = 0, code: UInt8 = 4, roll: Int16 = 0) -> Data {
            var raw = [UInt8](repeating: 0, count: 22)
            raw[0...5] = [0xa5, 0x5a, 1, 0x85, code, index]
            raw[6] = UInt8(truncatingIfNeeded: token)
            raw[7] = UInt8(token >> 8)
            raw[8] = UInt8(truncatingIfNeeded: UInt16(bitPattern: roll))
            raw[9] = UInt8(UInt16(bitPattern: roll) >> 8)
            return frame(raw)
        }

        link.connect(endpoint)
        try await until("connection") { model.connected }
        try await send(ordinary(10))
        try await send(sample(9) + sample(11) + sample(10, code: 6))
        XCTAssertTrue(model.faultSamples.isEmpty)
        try await send(sample(10, roll: 123))
        XCTAssertEqual(model.faultSamples.count, 1)
        XCTAssertEqual(model.faultSamples.first?.rollCD, 123)
        try await send(sample(10, roll: -12))
        XCTAssertEqual(model.faultSamples.first?.rollCD, 123, "replay must not replace a sample")
        XCTAssertEqual(model.faultSamples.count, 1)
        time += 0.1
        try await send(ordinary(11) + sample(11, index: 5, roll: -80) + sample(11, index: 1, roll: -30))
        XCTAssertEqual(model.faultSamples.map(\.sampleIndex), [0, 1, 5])
        try await send(sample(10, index: 2))
        XCTAssertEqual(model.faultSamples.count, 3)
        XCTAssertFalse(model.motionPermit)
        XCTAssertFalse(model.canDrive)

        // The repeated replay does not refresh the ordinary telemetry's age.
        time += 0.2
        try await send(sample(11, index: 2))
        XCTAssertEqual(model.faultSamples.count, 3)
        time += 0.26
        model.tick()
        XCTAssertFalse(model.isFresh)
        XCTAssertTrue(model.faultSamples.isEmpty)

        try await send(ordinary(12) + sample(12))
        XCTAssertEqual(model.faultSamples.count, 1)
        try await send(ordinary(13, state: 1, code: 0) + sample(13))
        XCTAssertTrue(model.faultSamples.isEmpty)
        try await send(ordinary(14, code: 6) + sample(14, code: 6))
        XCTAssertEqual(model.faultSamples.first?.faultCode, 6)
        try await send(ordinary(15, code: 5) + sample(15, code: 6))
        XCTAssertTrue(model.faultSamples.isEmpty)
        try await send(sample(15, code: 5))
        XCTAssertEqual(model.faultSamples.count, 1)
        try await send(ordinary(17, code: 5))
        XCTAssertTrue(model.faultSamples.isEmpty, "an unseen fault transition must not mix histories")
        try await send(sample(17, code: 5))
        XCTAssertEqual(model.faultSamples.count, 1)
        link.disconnect()
        XCTAssertTrue(model.faultSamples.isEmpty)
    }

    @MainActor
    func testDirectProfileHasIndependentPresetNamespace() {
        XCTAssertEqual(BalanceRemote.gainPresetKey(demoMode: false, official: true, direct0327: true),
                       "balance.config.v1.vehicle.official.direct0327")
        XCTAssertEqual(BalanceRemote.gainPresetKey(demoMode: false, official: true, direct0327: false),
                       "balance.config.v1.vehicle.official")
        XCTAssertEqual(BalanceRemote.gainPresetKey(demoMode: false, official: false, direct0327: false),
                       "balance.config.v1.vehicle")
        XCTAssertEqual(BalanceRemote.gainPresetKey(demoMode: true, official: true, direct0327: true),
                       "balance.config.v1.demo")
    }

    @MainActor
    func testOfficialAndLegacyGainPresetsUseSeparateUnitsAndDemoStaysLegacy() {
        let domain = "balance-test-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: domain)!
        defer { defaults.removePersistentDomain(forName: domain) }
        var time = 1.0
        let model = BalanceRemote(startTimer: false, clock: { time }, preferences: defaults)
        let old = BalanceConfig(angleKp: 70, angleKi: 8)
        var official = BalanceConfig.official
        official.angleKp = 1900
        official.angleKi = 2

        model.draft = old
        model.savePreset()
        model.draft = official
        model.savePreset()
        XCTAssertEqual(defaults.array(forKey: "balance.config.v1.vehicle") as? [Int],
                       old.values.map(Int.init) + [Int(old.directions), Int(old.angleKi)])
        XCTAssertEqual(defaults.array(forKey: "balance.config.v1.vehicle.official") as? [Int],
                       official.values.map(Int.init) + [Int(official.directions), Int(official.angleKi)])
        model.draft = BalanceConfig()
        model.loadPreset()
        XCTAssertEqual(model.draft, old)
        model.draft = .official
        model.loadPreset()
        XCTAssertEqual(model.draft, official)
        model.loadDefaultConfiguration()
        XCTAssertEqual(model.draft, BalanceConfig.official)

        model.setDemo(true)
        for _ in 0..<8 { time += 0.05; model.tick() }
        XCTAssertEqual(model.draft, BalanceConfig())
        XCTAssertEqual(model.telemetry?.config, BalanceConfig())
        model.draft = .official
        XCTAssertTrue(model.configDirty)
        model.applyConfiguration()
        XCTAssertNil(model.pendingAction, "cannot write official gains to legacy demo")
        model.savePreset()
        XCTAssertNil(defaults.array(forKey: "balance.config.v1.demo"))
        XCTAssertTrue(model.noticeIsError)
        model.configurationFromVehicle()
        XCTAssertFalse(model.configDirty)
        XCTAssertFalse(model.draft.isOfficial)
    }

}
