import XCTest
@testable import Balance

final class BalanceStartTests: XCTestCase {
    private func frame(_ angle: Int16 = -3440, token: UInt16 = 22, voltage: UInt16 = 11360,
                       state: BalanceState = .locked, config: BalanceConfig = BalanceConfig(),
                       fault: UInt8 = 0, output: Int16 = 0, flags: UInt8 = 0x7c, sequence: UInt8 = 5,
                       progress: UInt8? = nil) -> BalanceTelemetry {
        BalanceTelemetry(sequence: sequence, token: token, state: state, faultCode: fault,
                         batteryMV: voltage, angle: angle, angularVelocity: 0,
                         encoderM1: 0, encoderM2: 0, pwmM1: output, pwmM2: output,
                         config: config, calibrationProgress: progress ?? (state == .calibrating ? 30 : 100),
                         flags: flags, droppedFrames: 0)
    }
    private func report(_ token: UInt16 = 22, _ mask: UInt8 = 2) -> BalanceRecoveryReport {
        BalanceRecoveryReport(sequence: 0, mode: 0, token: token, stage: .idle, result: .none,
                              permissions: mask, initialAngle: 0, closestAngle: 0,
                              peakAngularVelocity: 0, durationMS: 0, encoderM1: 0)
    }
    private func decide(_ t: BalanceTelemetry, _ r: BalanceRecoveryReport?,
                        start: UInt16 = 21, time: Double = 1,
                        neutral: Bool = true, recent: Bool = true, active: Bool = true) -> BalanceStart.Decision {
        BalanceStart(token: start, configuration: BalanceConfig(), started: 0)
            .evaluate(t, report: r, now: time, neutral: neutral, recent: recent, canContinue: active)
    }
    func testStartUsesOnePolicyForBothLeanDirectionsAndUpright() {
        for angle: Int16 in [-3890,-3440,-580,-105,0,52,430,1476,3590] {
            XCTAssertEqual(decide(frame(angle), report()), .send)
            XCTAssertEqual(decide(frame(angle), report(22,5)), .wait)
        }
        XCTAssertEqual(decide(frame(5900), report(22,0)),.wait)
        XCTAssertEqual(decide(frame(state: .calibrating),report()), .wait)
    }
    func testWaitAndOutcomeExplainDifferentStopsWithoutGrantingPermission() {
        XCTAssertTrue(BalanceStart.waitHint(frame(voltage: 3573), permitted: false).contains("3.57 V"))
        XCTAssertTrue(BalanceStart.waitHint(frame(state: .calibrating), permitted: false).contains("校准"))
        XCTAssertTrue(BalanceStart.waitHint(frame(-5230), permitted: false).contains("-52.3°"))
        XCTAssertTrue(BalanceStart.waitHint(frame(3440), permitted: false).contains("姿态"))
        XCTAssertTrue(BalanceStart.waitHint(frame(0), permitted: true).contains("回执"))
        XCTAssertNotEqual(RecoveryResult.noLift.label, RecoveryResult.wheelFeedback.label)
        XCTAssertEqual(decide(frame(0),report(22,0)), .wait)
    }
    func testWaitRequiresPostConfirmationPairedReport() {
        XCTAssertEqual(decide(frame(), nil), .wait)
        XCTAssertEqual(decide(frame(),report(21)), .wait)
        XCTAssertEqual(decide(frame(),report(23)), .wait)
        XCTAssertEqual(decide(frame(),report(),start:22), .wait)
        XCTAssertEqual(decide(frame(token:0),report(0),start:.max), .send)
        XCTAssertEqual(decide(frame(),report(),start:23), .cancel)
        XCTAssertEqual(decide(frame(),report(),neutral:false), .wait)
        XCTAssertEqual(decide(frame(),report(),recent:false), .wait)
    }
    func testPendingStartIsCanceledOnUnsafeChangeAndHasHardExpiry() {
        for unsafe in [frame(voltage:5901),frame(voltage:3500),frame(voltage:13100),
                       frame(state:.fault),frame(state:.linkLost),frame(state:.recovering),
                       frame(state:.jogging),frame(state:.balancing),frame(fault:6),frame(output:100),
                       frame(config:BalanceConfig(angleKp:75))] {
            XCTAssertEqual(decide(unsafe,report()), .cancel)
        }
        XCTAssertEqual(decide(frame(),report(),time:4.99),.send)
        XCTAssertEqual(decide(frame(),report(),time:5),.cancel)
        XCTAssertEqual(decide(frame(),report(),active:false),.cancel)
    }
    func testOfficialMarkerNeverDowngradesToArmWithoutRecoveryReport() {
        let official = frame(config: .official)
        for count in [0, 1, 11, 12, 13, 100] {
            XCTAssertEqual(BalanceStart.route(telemetry: official, hasRecoveryReport: false,
                                             demoMode: false, sampleCount: count), .recovery)
        }
        let request = BalanceStart(token: 21, configuration: .official, started: 0)
        XCTAssertEqual(request.evaluate(official, report: nil, now: 1,
                                        neutral: true, recent: true, canContinue: true), .wait)
        XCTAssertEqual(request.evaluate(official, report: report(), now: 1,
                                        neutral: true, recent: true, canContinue: true), .send)
    }

    func testLegacyIdentificationAndLinkLostReacquisitionRemainAvailable() {
        let legacy = frame()
        XCTAssertEqual(BalanceStart.route(telemetry: legacy, hasRecoveryReport: false,
                                         demoMode: false, sampleCount: 11), .identifying)
        XCTAssertEqual(BalanceStart.route(telemetry: legacy, hasRecoveryReport: false,
                                         demoMode: false, sampleCount: 12), .legacyArm)
        XCTAssertEqual(BalanceStart.route(telemetry: legacy, hasRecoveryReport: true,
                                         demoMode: false, sampleCount: 1), .recovery)
        XCTAssertEqual(BalanceStart.route(telemetry: legacy, hasRecoveryReport: false,
                                         demoMode: true, sampleCount: 0), .legacyArm)
        for config in [BalanceConfig(), .official] {
            let lost = frame(state: .linkLost, config: config)
            for reportSeen in [false, true] {
                XCTAssertEqual(BalanceStart.route(telemetry: lost, hasRecoveryReport: reportSeen,
                                                 demoMode: false, sampleCount: 1), .legacyArm)
            }
        }
    }

    func testDirect0327RoutesOnlyToArmWithFreshCapability() {
        let direct = frame(0, config: .direct0327, flags: 0x25)
        for count in [0, 12, 100] {
            XCTAssertEqual(BalanceStart.route(telemetry: direct, hasRecoveryReport: false,
                                             demoMode: false, sampleCount: count), .recovery)
            XCTAssertEqual(BalanceStart.route(telemetry: direct, hasRecoveryReport: true,
                                             demoMode: false, sampleCount: count, isDirect0327: true), .direct0327Arm)
        }
        XCTAssertTrue(BalanceStart.directArmReady(direct, capabilityFresh: true))
        XCTAssertFalse(BalanceStart.directArmReady(direct, capabilityFresh: false))
        let lost = frame(0, state: .linkLost, config: .direct0327, output: 20, flags: 0x25)
        XCTAssertEqual(BalanceStart.route(telemetry: lost, hasRecoveryReport: true,
                                         demoMode: false, sampleCount: 1, isDirect0327: true), .direct0327Arm)
        XCTAssertTrue(BalanceStart.directArmReady(lost, capabilityFresh: true))
        XCTAssertFalse(BalanceStart.directArmReady(lost, capabilityFresh: false))
        XCTAssertEqual(BalanceStart.route(telemetry: frame(config: .official), hasRecoveryReport: true,
                                         demoMode: false, sampleCount: 100), .recovery)
    }

    func testDirect0327ArmRequiresFirmwarePermissionAndSafeConfiguration() {
        var wrongAxis = BalanceConfig.direct0327
        wrongAxis.directions |= 0x20
        var wrongKi = BalanceConfig.direct0327
        wrongKi.angleKi = 2
        for unsafe in [
            frame(3400, config: .direct0327, flags: 0x24),
            frame(0, config: .direct0327, flags: 0x21),
            frame(0, voltage: 3573, config: .direct0327, flags: 0x25),
            frame(0, voltage: 13351, config: .direct0327, flags: 0x25),
            frame(0, state: .calibrating, config: .direct0327, flags: 0x25),
            frame(0, state: .fault, config: .direct0327, flags: 0x25),
            frame(0, state: .recovering, config: .direct0327, flags: 0x25),
            frame(0, config: .direct0327, fault: 8, flags: 0x25),
            frame(0, config: .direct0327, output: 15, flags: 0x25),
            frame(0, config: wrongAxis, flags: 0x25),
            frame(0, config: wrongKi, flags: 0x25)
        ] {
            XCTAssertFalse(BalanceStart.directArmReady(unsafe, capabilityFresh: true))
        }
        var marker = report(22, 2)
        marker.isDirect0327 = true
        let request = BalanceStart(token: 21, configuration: .direct0327, started: 0)
        XCTAssertEqual(request.evaluate(frame(0, config: .direct0327, flags: 0x25), report: marker,
                                       now: 1, neutral: true, recent: true, canContinue: true), .wait)
    }

    func testAutomaticRouteAndHealthyDriveEligibility() {
        let locked = frame(0, config: .direct0327, flags: 0x25)
        for mode in [DirectBalanceMode.automaticWaiting, .automaticBalancing, .automaticRecovering] {
            XCTAssertEqual(BalanceStart.route(telemetry: locked, hasRecoveryReport: true,
                demoMode: false, sampleCount: 20, isDirect0327: true, directMode: mode), .direct0327Automatic)
        }
        XCTAssertEqual(BalanceStart.route(telemetry: locked, hasRecoveryReport: true,
            demoMode: false, sampleCount: 20, isDirect0327: true, directMode: .automaticSpent), .direct0327Arm)
        var capability = report(22, 0)
        capability.isDirect0327 = true
        capability.directMode = .automaticBalancing
        let running = frame(0, state: .balancing, config: .direct0327, output: 20, flags: 0x24)
        XCTAssertTrue(BalanceStart.automaticDriveHealthy(running, report: capability,
                                                         capabilityFresh: true, configMatches: true))
        for progress: UInt8 in [0, 10, 99] {
            let cold = frame(500, state: .balancing, config: .direct0327, output: 956,
                             flags: 0x24, progress: progress)
            XCTAssertTrue(BalanceStart.automaticDriveHealthy(cold, report: capability,
                                                             capabilityFresh: true, configMatches: true))
            XCTAssertFalse(BalanceStart.directArmReady(
                frame(0, config: .direct0327, flags: 0x25, progress: progress), capabilityFresh: true))
        }
        for sample in [locked, frame(state: .linkLost, config: .direct0327),
                       frame(voltage: 3500, state: .balancing, config: .direct0327),
                       frame(state: .balancing, config: .direct0327, fault: 5),
                       frame(state: .balancing, config: .direct0327, flags: 0x20)] {
            XCTAssertFalse(BalanceStart.automaticDriveHealthy(sample, report: capability,
                                                              capabilityFresh: true, configMatches: true))
        }
        XCTAssertFalse(BalanceStart.automaticDriveHealthy(running, report: capability,
                                                          capabilityFresh: false, configMatches: true))
        XCTAssertFalse(BalanceStart.automaticDriveHealthy(running, report: capability,
                                                          capabilityFresh: true, configMatches: false))
        for mode in [DirectBalanceMode.automaticWaiting, .automaticRecovering] {
            capability.directMode = mode
            XCTAssertFalse(BalanceStart.automaticDriveHealthy(running, report: capability,
                                                              capabilityFresh: true, configMatches: true))
        }
    }

    func testAutomaticNeutralSyncRequiresNewAcknowledgedDriveAndResets() {
        var sync = AutoNeutralSync()
        let acknowledged = frame(0, token: 2, state: .balancing, config: .direct0327, flags: 0x24, sequence: 1)
        XCTAssertFalse(sync.confirmed(by: acknowledged, now: 0.2))
        sync.record(sequence: 254, token: 65534, now: 0.0)
        sync.record(sequence: 255, token: 65535, now: 0.05)
        XCTAssertFalse(sync.confirmed(by: frame(token: 0, flags: 0x24, sequence: 255), now: 0.08))
        sync.record(sequence: 0, token: 0, now: 0.1)
        sync.record(sequence: 1, token: 1, now: 0.15)
        XCTAssertFalse(sync.confirmed(by: acknowledged, now: 0.18))
        sync.record(sequence: 2, token: 2, now: 0.2)
        XCTAssertTrue(sync.confirmed(by: frame(token: 3, flags: 0x24, sequence: 2), now: 0.23))
        XCTAssertFalse(sync.confirmed(by: frame(token: 1, flags: 0x24, sequence: 1), now: 0.23))
        XCTAssertFalse(sync.confirmed(by: frame(token: 3, flags: 0x24, sequence: 42), now: 0.23))
        XCTAssertFalse(sync.confirmed(by: frame(token: 3, flags: 0x20, sequence: 2), now: 0.23))
        XCTAssertFalse(sync.confirmed(by: frame(token: 3, flags: 0x24, sequence: 2), now: 0.40))
        sync.reset()
        XCTAssertFalse(sync.confirmed(by: acknowledged, now: 0.20))
        sync.record(sequence: 5, token: 2, now: 0.5)
        sync.record(sequence: 6, token: 3, now: 0.7)
        XCTAssertFalse(sync.confirmed(by: frame(token: 4, sequence: 6), now: 0.71))
    }

    @MainActor
    func testDemoUsesLegacyArmAndNeverQueuesRecovery() {
        var now=1.0
        let m=BalanceRemote(startTimer:false,clock:{now})
        XCTAssertFalse(m.canStartBalance)
        m.setDemo(true)
        for _ in 0..<8 {now+=0.05;m.tick()}
        XCTAssertTrue(m.canStartBalance)
        XCTAssertFalse(m.startBalanceUsesRecovery)
        m.recover(.selfRise)
        XCTAssertFalse(m.waitingForBalance)
        XCTAssertNil(m.pendingAction)
        m.arm()
        now+=0.05;m.tick();now+=0.05;m.tick()
        XCTAssertTrue(m.canDrive)
    }
}
