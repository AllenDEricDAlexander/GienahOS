import Darwin
import Foundation
import XCTest
@testable import Balance

final class WireTests: XCTestCase {
    func testPairedRadioPrecedesSameNamedSerialPort() {
        let native = BalanceEndpoint.classic(name: "BT04-A", address: "test", knownSPP: true)
        let serial = BalanceEndpoint.serial(path: "/dev/cu.BT04-A")
        let usb = BalanceEndpoint.serial(path: "/dev/cu.usbserial-140")
        XCTAssertTrue(native.isNativeModule)
        XCTAssertFalse(serial.isNativeModule)
        XCTAssertFalse(usb.isNativeModule)
        XCTAssertLessThan(native.displayRank, serial.displayRank)
        XCTAssertLessThan(serial.displayRank, usb.displayRank)
        XCTAssertTrue(native.detail.contains("SPP"))
        XCTAssertNotEqual(native.id, serial.id)
    }

    private func bytes(_ hex: String) -> Data {
        let characters = Array(hex)
        precondition(characters.count.isMultiple(of: 2))
        return Data(stride(from: 0, to: characters.count, by: 2).map {
            UInt8(String(characters[$0...($0 + 1)]), radix: 16)!
        })
    }

    // Fixed vectors generated independently with Python's binascii.crc_hqx(seed: 0xffff).
    private var telemetry: Data {
        bytes("a55a0180fe18341202004a2e2efb59010a00f5ff0102fefd41005e0105001e0006ff64056745c4e4")
    }

    func testRecordedBenchFramesIdentifyOnlyTheRequestedPulse() throws {
        // Captured with the wheels suspended. The operator saw no wheel rotation.
        let frames = [
            "a55a01806a080c0805006b2c6e010000fcff00007800000041005e0105001e00000064040700ec1b",
            "a55a01808908101105005b2cc1ff02000000fdff0000780041005e0105001e000000640409006b40"
        ]
        func decode(_ data: Data) throws -> BalanceTelemetry {
            var parser = BalanceParser()
            return try XCTUnwrap(parser.append(data).first)
        }
        for (idx, hex) in frames.enumerated() {
            let wheel = idx + 1
            var data = bytes(hex)
            let sample = try decode(data)
            XCTAssertTrue(sample.matchesJogRequest(wheel: wheel, direction: 1))
            XCTAssertFalse(sample.matchesJogRequest(wheel: 3 - wheel, direction: 1))
            XCTAssertFalse(sample.matchesJogRequest(wheel: wheel, direction: -1))
            func withCRC(_ payload: Data) -> Data {
                let crc = BalanceWire.crc16(payload.prefix(38))
                return Data(payload.prefix(38)) + Data([UInt8(truncatingIfNeeded: crc), UInt8(crc >> 8)])
            }
            // An encoder count is not part of an acknowledgement.
            data.replaceSubrange(16..<20, with: [0, 0, 0, 0])
            XCTAssertTrue(try decode(withCRC(data)).matchesJogRequest(wheel: wheel, direction: 1))
            data[5] |= UInt8(1 << idx)
            XCTAssertFalse(try decode(withCRC(data)).matchesJogRequest(wheel: wheel, direction: 1))
            XCTAssertTrue(try decode(withCRC(data)).matchesJogRequest(wheel: wheel, direction: -1))
            data[5] = 8
            data[20 + idx * 2] = 1
            XCTAssertFalse(try decode(withCRC(data)).matchesJogRequest(wheel: wheel, direction: 1))
            data[20] = 120
            data[22] = 120
            XCTAssertFalse(try decode(withCRC(data)).matchesJogRequest(wheel: wheel, direction: 1))
        }
        let after = try decode(bytes("a55a01806a080d080100c62c6f010400f5ff00000000000041005e0105001e000000640407002200"))
        XCTAssertEqual(after.encoderM1, -11)
        XCTAssertFalse(after.matchesJogRequest(wheel: 1, direction: 1))
    }

    func testCRCAndCommandGoldenVectors() {
        XCTAssertEqual(BalanceWire.crc16(Data("123456789".utf8)), 0x29b1)
        XCTAssertEqual(
            BalanceWire.command(.drive, sequence: 0xfe, token: 0x1234, values: [300, -700]),
            bytes("a55a0101fe0034122c0144fd000000000000d4fe")
        )
        XCTAssertEqual(
            BalanceWire.command(.emergencyStop, sequence: 0xff, token: 0),
            bytes("a55a0104ff000000000000000000000000002e18")
        )
        XCTAssertEqual(
            BalanceWire.command(.configure, sequence: 1, token: 0x9876, flag: 8,
                                values: [65, 350, 5, 30, -250]),
            bytes("a55a01060108769841005e0105001e0006ff2ed6")
        )
        XCTAssertEqual(
            BalanceWire.command(.jog, sequence: 0, token: 0x1111, flag: 0xa5, values: [2, -1]),
            bytes("a55a010700a511110200ffff0000000000007cc9")
        )
    }

    func testStartJogGoldenVectorAndCapability() throws {
        XCTAssertEqual(BalanceWire.command(.startJog, sequence: 0x23, token: 0x1234,
                                           flag: 0x5a, values: [2, -1]),
                       bytes("a55a0108235a34120200ffff000000000000c78b"))
        XCTAssertTrue(BalanceWire.command(.startJog, sequence: 1, token: 2,
                                          flag: 0xa5, values: [2, 1]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.jog, sequence: 1, token: 2,
                                          flag: 0x5a, values: [2, 1]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.startJog, sequence: 1, token: 2,
                                          flag: 0x5a, values: [1, 1, 1]).isEmpty)
        var frame = telemetry
        let old = try XCTUnwrap(BalanceWire.parseTelemetry(Array(frame)))
        XCTAssertFalse(old.supportsStartJog)
        frame[35] |= 8
        let crc = BalanceWire.crc16(frame.prefix(38))
        frame[38] = UInt8(truncatingIfNeeded: crc)
        frame[39] = UInt8(crc >> 8)
        XCTAssertTrue(try XCTUnwrap(BalanceWire.parseTelemetry(Array(frame))).supportsStartJog)
        XCTAssertEqual(JogMode.startTest.target(wheel: 2, direction: 1,
                                               config: BalanceConfig(directions: 2)), -240)
    }

    func testMixedJogReportsAndTelemetryAtEveryBoundary() throws {
        let report = bytes("a55a0181230210ff9600ffff16001e001e00e22b03001e92")
        let decoded = try XCTUnwrap(BalanceWire.parseJogReport(Array(report)))
        XCTAssertEqual(decoded, BalanceJogReport(sequence: 0x23, wheel: 2, target: -240,
                                                 durationMS: 150, rawM1: -1, rawM2: 22,
                                                 checkedCycles: 30, outputCycles: 30,
                                                 minimumVM: 11234, statusBits: 3))
        XCTAssertTrue(decoded.outputsZero)
        XCTAssertTrue(decoded.expiredNormally)
        let packet = try XCTUnwrap(BalanceWire.parseTelemetry(Array(telemetry)))
        let stream = telemetry + report + telemetry
        let expected: [BalanceIncomingFrame] = [.telemetry(packet), .jogReport(decoded), .telemetry(packet)]
        for split in 0...stream.count {
            var parser = BalanceParser()
            let first = parser.appendFrames(stream.prefix(split))
            let second = parser.appendFrames(stream.dropFirst(split))
            XCTAssertEqual(first + second, expected, "split \(split)")
        }
        var parser = BalanceParser()
        XCTAssertEqual(parser.append(stream), [packet, packet])
        var invalid = report
        invalid[19] ^= 0x20
        XCTAssertEqual(parser.appendFrames(invalid + report + telemetry),
                       [.jogReport(decoded), .telemetry(packet)])
        XCTAssertEqual(parser.appendFrames(telemetry.prefix(10) + report + telemetry),
                       [.jogReport(decoded), .telemetry(packet)])
    }

    func testJogReportMustMatchCurrentSequenceWheelTargetAndWindow() {
        let report = BalanceJogReport(sequence: 12, wheel: 2, target: -240,
                                      durationMS: 150, rawM1: 0, rawM2: 20,
                                      checkedCycles: 30, outputCycles: 30, minimumVM: 11200, statusBits: 3)
        XCTAssertTrue(JogReportExpectation(sequence: 12, wheel: 2, target: -240, sentAt: 2).matches(report, now: 2.2))
        XCTAssertFalse(JogReportExpectation(sequence: 13, wheel: 2, target: -240, sentAt: 2).matches(report, now: 2.2))
        XCTAssertFalse(JogReportExpectation(sequence: 12, wheel: 1, target: -240, sentAt: 2).matches(report, now: 2.2))
        XCTAssertFalse(JogReportExpectation(sequence: 12, wheel: 2, target: 240, sentAt: 2).matches(report, now: 2.2))
        XCTAssertFalse(JogReportExpectation(sequence: 12, wheel: 2, target: -240, sentAt: 2).matches(report, now: 1.9))
        XCTAssertFalse(JogReportExpectation(sequence: 12, wheel: 2, target: -240, sentAt: 2).matches(report, now: 6.6))
    }

    func testObservationCommandCapabilityAndDefaultDirection() throws {
        XCTAssertEqual(BalanceConfig().directions, 0x4b)
        XCTAssertEqual(JogMode.normal.target(wheel: 1, direction: 1,
                                              config: BalanceConfig(directions: 0x08)), 120)
        XCTAssertEqual(JogMode.observation.target(wheel: 1, direction: 1, config: BalanceConfig()), -240)
        XCTAssertEqual(JogMode.observation.durationMS, 3000)
        XCTAssertEqual(JogMode.observation.cooldown, 6)
        XCTAssertEqual(BalanceWire.command(.observeJog, sequence: 0x23, token: 0x1234,
                                           flag: 0xc3, values: [2, -1]),
                       bytes("a55a010923c334120200ffff00000000000016c8"))
        XCTAssertTrue(BalanceWire.command(.observeJog, sequence: 1, token: 2,
                                          flag: 0x5a, values: [2, 1]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.observeJog, sequence: 1, token: 2,
                                          flag: 0xc3, values: [1, 1, 1]).isEmpty)
        var frame = telemetry
        frame[35] |= 0x10
        let crc = BalanceWire.crc16(frame.prefix(38))
        frame[38] = UInt8(truncatingIfNeeded: crc)
        frame[39] = UInt8(crc >> 8)
        let sample = try XCTUnwrap(BalanceWire.parseTelemetry(Array(frame)))
        XCTAssertTrue(sample.supportsObservationJog)
        XCTAssertFalse(sample.supportsStartJog)
    }

    func testThreeFrameTypesAndObservationReportPairing() throws {
        let pulseBytes = bytes("a55a0181230210ffb80bffffe90058025802e22b0300acf3")
        let observationBytes = bytes("a55a0182230277007800ec0003000200b80b0f000000f75e")
        let pulse = try XCTUnwrap(BalanceWire.parseJogReport(Array(pulseBytes)))
        let observation = try XCTUnwrap(BalanceWire.parseObservationReport(Array(observationBytes)))
        XCTAssertEqual(observation, BalanceObservationReport(sequence: 0x23, wheel: 2,
            aEdges: 119, bEdges: 120, forwardTransitions: 236, reverseTransitions: 3,
            invalidTransitions: 2, durationMS: 3000, statesMask: 15))
        let sample = try XCTUnwrap(BalanceWire.parseTelemetry(Array(telemetry)))
        let stream = observationBytes + telemetry + pulseBytes
        let expected: [BalanceIncomingFrame] = [.observationReport(observation), .telemetry(sample), .jogReport(pulse)]
        for split in 0...stream.count {
            var parser = BalanceParser()
            let first = parser.appendFrames(stream.prefix(split))
            let second = parser.appendFrames(stream.dropFirst(split))
            XCTAssertEqual(first + second, expected, "split \(split)")
        }
        var parser = BalanceParser()
        XCTAssertEqual(parser.append(stream), [sample])
        var corrupt = observationBytes
        corrupt[20] = 1
        let crc = BalanceWire.crc16(corrupt.prefix(22))
        corrupt[22] = UInt8(truncatingIfNeeded: crc)
        corrupt[23] = UInt8(crc >> 8)
        XCTAssertNil(BalanceWire.parseObservationReport(Array(corrupt)))
        XCTAssertEqual(parser.appendFrames(corrupt + observationBytes), [.observationReport(observation)])

        var expectation = JogReportExpectation(sequence: 0x23, wheel: 2, target: -240, sentAt: 10, mode: .observation)
        XCTAssertTrue(expectation.accept(observation, now: 13.05))
        XCTAssertNil(expectation.observation)
        XCTAssertFalse(expectation.complete)
        XCTAssertFalse(expectation.accept(observation, now: 13.06), "duplicate report")
        XCTAssertTrue(expectation.accept(pulse, now: 13.1))
        XCTAssertEqual(expectation.observation, observation)
        XCTAssertTrue(expectation.complete)
        XCTAssertFalse(expectation.accept(pulse, now: 13.2))
        var old = JogReportExpectation(sequence: 0x23, wheel: 2, target: -240, sentAt: 10, mode: .observation)
        XCTAssertFalse(old.accept(observation, now: 14.51))
        XCTAssertFalse(old.accept(pulse, now: 14.51))
        var startOnly = JogReportExpectation(sequence: 0x23, wheel: 2, target: -240, sentAt: 10, mode: .startTest)
        XCTAssertFalse(startOnly.accept(observation, now: 10.3))
    }

    func testObservationEncoderWarningUsesBothRawAndPhaseEvidence() {
        let stopped = BalanceJogReport(sequence: 1, wheel: 1, target: -240, durationMS: 3000,
                                       rawM1: 0, rawM2: 0, checkedCycles: 600,
                                       outputCycles: 600, minimumVM: 11000, statusBits: 3)
        let bad = BalanceObservationReport(sequence: 1, wheel: 1, aEdges: 12, bEdges: 0,
            forwardTransitions: 6, reverseTransitions: 6, invalidTransitions: 0, durationMS: 3000, statesMask: 3)
        XCTAssertTrue(bad.suggestsEncoderCheck(pulse: stopped))
        let active = BalanceObservationReport(sequence: 1, wheel: 1, aEdges: 20, bEdges: 20,
            forwardTransitions: 40, reverseTransitions: 0, invalidTransitions: 0, durationMS: 3000, statesMask: 15)
        XCTAssertTrue(active.suggestsEncoderCheck(pulse: stopped), "MCU timer did not count sufficient observed edges")
        let rotated = BalanceJogReport(sequence: 1, wheel: 1, target: -240, durationMS: 3000,
                                       rawM1: 40, rawM2: 0, checkedCycles: 600,
                                       outputCycles: 600, minimumVM: 11000, statusBits: 3)
        XCTAssertFalse(active.suggestsEncoderCheck(pulse: rotated))
    }

    func testAngleKiCapabilityAndPackedConfiguration() throws {
        XCTAssertEqual(BalanceConfig().angleKi, 4)
        let config = BalanceConfig(zeroAngle: -10, angleKi: 4)
        XCTAssertEqual(config.values, [65, 350, 5, 30, -10])
        XCTAssertEqual(config.pidValues, [1089, 350, 5, 30, -10])
        XCTAssertEqual(BalanceWire.command(.configurePID, sequence: 0x23, token: 0x1234,
                                           flag: 0x4b, values: config.pidValues),
                       bytes("a55a010a234b341241045e0105001e00f6ffb24b"))
        XCTAssertEqual(BalanceWire.configuration(.configurePID, flag: 0x4b, values: config.pidValues), config)
        XCTAssertEqual(BalanceWire.configuration(.configure, flag: 0x4b, values: config.values),
                       config.forFirmware(supportsAngleKi: false))
        XCTAssertEqual(config.forFirmware(supportsAngleKi: true), config)
        XCTAssertEqual(config.forFirmware(supportsAngleKi: false).angleKi, 0)

        // Independent fixed legacy telemetry remains Ki=0, while every high
        // slot of a new frame maps to the actual Ki instead of its index.
        for slot in 0...7 {
            var frame = telemetry
            let oldFlags = frame[35] & 0x1f
            frame[35] = oldFlags | (UInt8(slot) << 5)
            let crc = BalanceWire.crc16(frame.prefix(38))
            frame[38] = UInt8(truncatingIfNeeded: crc)
            frame[39] = UInt8(crc >> 8)
            let sample = try XCTUnwrap(BalanceWire.parseTelemetry(Array(frame)))
            XCTAssertEqual(sample.supportsAngleKi, slot != 0)
            XCTAssertEqual(sample.config.angleKi, Int16(max(slot - 1, 0) * 2))
            XCTAssertEqual(sample.flags & 0x1f, oldFlags)
            XCTAssertEqual(sample.config.values, [65, 350, 5, 30, -250])
        }
        for actualKi: Int16 in [-2, 1, 3, 14, 255] {
            XCTAssertFalse(BalanceConfig(angleKi: actualKi).isValid)
            let packed = Int16(bitPattern: UInt16(truncatingIfNeeded: actualKi) << 8 | 65)
            XCTAssertTrue(BalanceWire.command(.configurePID, sequence: 1, token: 2,
                                              flag: 0x4b, values: [packed, 350, 5, 30, 0]).isEmpty)
        }
        for kp: Int16 in [4, 201, 255] {
            XCTAssertTrue(BalanceWire.command(.configurePID, sequence: 1, token: 2,
                                              flag: 0x4b, values: [kp | (4 << 8), 350, 5, 30, 0]).isEmpty)
        }
        XCTAssertTrue(BalanceWire.command(.configurePID, sequence: 1, token: 2,
                                          flag: 0xcb, values: config.pidValues).isEmpty)
        XCTAssertTrue(BalanceWire.command(.configure, sequence: 1, token: 2,
                                          flag: 0x4b, values: config.pidValues).isEmpty)
        XCTAssertTrue(BalanceWire.command(.configurePID, sequence: 1, token: 2,
                                          flag: 0x4b, values: [1040, 2001, 5, 30, 0]).isEmpty)
        XCTAssertEqual(BalanceConfig(angleKi: 3).pidValues, [])
    }

    func testObservationWarnsForSustainedPhaseImbalance() {
        let pulse = BalanceJogReport(sequence: 1, wheel: 2, target: 240, durationMS: 3000,
            rawM1: 0, rawM2: 2894, checkedCycles: 600, outputCycles: 600,
            minimumVM: 11500, statusBits: 3)
        let unequal = BalanceObservationReport(sequence: 1, wheel: 2, aEdges: 1983, bEdges: 1447,
            forwardTransitions: 3162, reverseTransitions: 268, invalidTransitions: 0,
            durationMS: 3000, statesMask: 15)
        XCTAssertTrue(unequal.suggestsEncoderCheck(pulse: pulse))
        let balanced = BalanceObservationReport(sequence: 1, wheel: 2, aEdges: 1720, bEdges: 1710,
            forwardTransitions: 3162, reverseTransitions: 268, invalidTransitions: 0,
            durationMS: 3000, statesMask: 15)
        XCTAssertFalse(balanced.suggestsEncoderCheck(pulse: pulse))
        let short = BalanceObservationReport(sequence: 1, wheel: 2, aEdges: 9, bEdges: 7,
            forwardTransitions: 16, reverseTransitions: 0, invalidTransitions: 0,
            durationMS: 100, statesMask: 15)
        XCTAssertFalse(short.suggestsEncoderCheck(pulse: pulse))
    }

    func testRecoveryCommandAndMixedDiagnosticPackets() throws {
        XCTAssertEqual(BalanceWire.command(.recover, sequence: 0x23, token: 0x1230,
                                           flag: 0x96, values: [2]),
                       bytes("a55a010b23963012020000000000000000008fb5"))
        for mode in RecoveryMode.allCases {
            XCTAssertEqual(BalanceWire.command(.recover, sequence: 1, token: 2, flag: 0x96,
                                               values: [Int16(mode.rawValue)]).count, 20)
        }
        XCTAssertTrue(BalanceWire.command(.recover, sequence: 1, token: 2,
                                          flag: 0x95, values: [1]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.recover, sequence: 1, token: 2,
                                          flag: 0x96, values: [4]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.recover, sequence: 1, token: 2,
                                          flag: 0x96, values: [2, 1]).isEmpty)
        let status = bytes("a55a01832302341204020000b20cd8ff0b0297042b00ce4d")
        let report = try XCTUnwrap(BalanceWire.parseRecoveryReport(Array(status)))
        XCTAssertEqual(report, BalanceRecoveryReport(sequence: 0x23, mode: 2, token: 0x1234,
            stage: .finished, result: .balanceAcquired, permissions: 0,
            initialAngle: 3250, closestAngle: -40, peakAngularVelocity: 523, durationMS: 1175, encoderM1: 43))
        let sample = try XCTUnwrap(BalanceWire.parseTelemetry(Array(telemetry)))
        let stream = telemetry + status + telemetry
        let expected: [BalanceIncomingFrame] = [.telemetry(sample), .recoveryReport(report), .telemetry(sample)]
        for split in 0...stream.count {
            var parser = BalanceParser()
            let first = parser.appendFrames(stream.prefix(split))
            let second = parser.appendFrames(stream.dropFirst(split))
            XCTAssertEqual(first + second, expected)
        }
        var parser = BalanceParser()
        XCTAssertEqual(parser.append(stream), [sample, sample])
        var corrupt = status
        corrupt[11] = 1
        let crc = BalanceWire.crc16(corrupt.prefix(22))
        corrupt[22] = UInt8(truncatingIfNeeded: crc)
        corrupt[23] = UInt8(crc >> 8)
        XCTAssertNil(BalanceWire.parseRecoveryReport(Array(corrupt)))
        XCTAssertEqual(parser.appendFrames(corrupt + status), [.recoveryReport(report)])
    }

    func testFaultSampleWireAndOptionalReplayStream() throws {
        // Independently generated with struct.pack('<H7h') and crc_hqx.
        let trigger = bytes("a55a0185040034124cfb00012ff82300f6ffe80318fcc9ed")
        let oldest = bytes("a55a0185041834124cfb00012ff82300f6ffe80318fcd874")
        let decoded = try XCTUnwrap(BalanceWire.parseFaultSample(Array(trigger)))
        XCTAssertEqual(decoded, BalanceFaultSample(faultCode: 4, sampleIndex: 0, token: 0x1234,
                                                  rollCD: -1204, pitchCD: 256, gyroDPS10: -2001,
                                                  encoderM1: 35, encoderM2: -10, pwmM1: 1000, pwmM2: -1000))
        let earlier = try XCTUnwrap(BalanceWire.parseFaultSample(Array(oldest)))
        XCTAssertEqual(earlier.ageMS, 480)

        var ordinary = telemetry
        ordinary[8] = 3
        ordinary[9] = 4
        ordinary.replaceSubrange(20..<24, with: [0, 0, 0, 0])
        let crc = BalanceWire.crc16(ordinary.prefix(38))
        ordinary[38] = UInt8(truncatingIfNeeded: crc)
        ordinary[39] = UInt8(crc >> 8)
        let currentFault = try XCTUnwrap(BalanceWire.parseTelemetry(Array(ordinary)))
        XCTAssertTrue(decoded.matches(currentFault))
        XCTAssertFalse(decoded.matches(try XCTUnwrap(BalanceWire.parseTelemetry(Array(telemetry)))))
        let stream = ordinary + trigger + oldest + telemetry
        let live = try XCTUnwrap(BalanceWire.parseTelemetry(Array(telemetry)))
        let expected: [BalanceIncomingFrame] = [.telemetry(currentFault), .faultSample(decoded),
                                               .faultSample(earlier), .telemetry(live)]
        for split in 0...stream.count {
            var parser = BalanceParser()
            let a = parser.appendFrames(stream.prefix(split))
            let b = parser.appendFrames(stream.dropFirst(split))
            XCTAssertEqual(a + b, expected)
        }
        var compatibility = BalanceParser()
        XCTAssertEqual(compatibility.append(stream), [currentFault, live])

        for (offset, value) in [(4, 0), (4, 11), (5, 25)] {
            var invalid = trigger
            invalid[offset] = UInt8(value)
            let crc = BalanceWire.crc16(invalid.prefix(22))
            invalid[22] = UInt8(truncatingIfNeeded: crc)
            invalid[23] = UInt8(crc >> 8)
            XCTAssertNil(BalanceWire.parseFaultSample(Array(invalid)))
        }
        var corrupted = trigger
        corrupted[12] ^= 1
        XCTAssertNil(BalanceWire.parseFaultSample(Array(corrupted)))
        var parser = BalanceParser()
        XCTAssertEqual(parser.appendFrames(corrupted + oldest + ordinary),
                       [.faultSample(earlier), .telemetry(currentFault)])
    }

    func testRecoveryDiagnosticsGoldenVectorAndMixedStream() throws {
        let diagnosticsBytes = bytes("a55a01842302351204011100feffe9ff3700a0005a00b373")
        let resultBytes = bytes("a55a01832302341204020000b20cd8ff0b0297042b00ce4d")
        let diagnostics = try XCTUnwrap(BalanceWire.parseRecoveryDiagnostics(Array(diagnosticsBytes)))
        XCTAssertEqual(diagnostics, BalanceRecoveryDiagnostics(
            sequence: 0x23, mode: 2, token: 0x1235, wheelStopCode: 4, launchVerification: 1,
            m1Window: 17, m2Window: -2, m2Net: -23, m2Edges: 55,
            maxDutyPermille: 160, firstDeviationMS: 90))
        let result = try XCTUnwrap(BalanceWire.parseRecoveryReport(Array(resultBytes)))
        var nextTelemetry = telemetry
        nextTelemetry[6] = 0x35
        let crc = BalanceWire.crc16(nextTelemetry.prefix(38))
        nextTelemetry[38] = UInt8(truncatingIfNeeded: crc)
        nextTelemetry[39] = UInt8(crc >> 8)
        let first = try XCTUnwrap(BalanceWire.parseTelemetry(Array(telemetry)))
        let second = try XCTUnwrap(BalanceWire.parseTelemetry(Array(nextTelemetry)))
        XCTAssertTrue(diagnostics.follows(result, telemetryToken: second.token))
        let stream = telemetry + resultBytes + nextTelemetry + diagnosticsBytes
        let expected: [BalanceIncomingFrame] = [.telemetry(first), .recoveryReport(result),
                                               .telemetry(second), .recoveryDiagnostics(diagnostics)]
        for split in 0...stream.count {
            var parser = BalanceParser()
            let a = parser.appendFrames(stream.prefix(split))
            let b = parser.appendFrames(stream.dropFirst(split))
            XCTAssertEqual(a + b, expected, "split \(split)")
        }
        // The existing telemetry API deliberately excludes both diagnostic frames.
        var parser = BalanceParser()
        XCTAssertEqual(parser.append(stream), [first, second])
        XCTAssertEqual(parser.append(telemetry + resultBytes), [first], "old firmware")
        var corrupted = diagnosticsBytes
        corrupted[10] ^= 0x80
        XCTAssertEqual(parser.appendFrames(corrupted + nextTelemetry + diagnosticsBytes),
                       [.telemetry(second), .recoveryDiagnostics(diagnostics)])
    }

    func testRecoveryDiagnosticsRejectInvalidFieldsAndWrongOrder() throws {
        let frame = bytes("a55a01842302351204011100feffe9ff3700a0005a00b373")
        func withCRC(_ mutation: (inout Data) -> Void) -> Data {
            var candidate = frame
            mutation(&candidate)
            let crc = BalanceWire.crc16(candidate.prefix(22))
            candidate[22] = UInt8(truncatingIfNeeded: crc)
            candidate[23] = UInt8(crc >> 8)
            return candidate
        }
        for (offset, value): (Int, UInt8) in [(5, 0), (5, 4), (8, 6), (9, 3), (19, 3)] {
            XCTAssertNil(BalanceWire.parseRecoveryDiagnostics(Array(withCRC { $0[offset] = value })))
        }
        XCTAssertNil(BalanceWire.parseRecoveryDiagnostics(Array(withCRC {
            $0[18] = 0x8b; $0[19] = 2
        })), "651 permille exceeds the new ceiling")
        XCTAssertEqual(BalanceWire.parseRecoveryDiagnostics(Array(withCRC {
            $0[18] = 0x8a; $0[19] = 2
        }))?.maxDutyPermille, 650)
        let diagnostics = try XCTUnwrap(BalanceWire.parseRecoveryDiagnostics(Array(frame)))
        func terminal(sequence: UInt8 = 0x23, mode: UInt8 = 2, token: UInt16 = 0x1234,
                      stage: RecoveryStage = .finished, result: RecoveryResult = .wheelFeedback) -> BalanceRecoveryReport {
            BalanceRecoveryReport(sequence: sequence, mode: mode, token: token, stage: stage,
                result: result, permissions: 0, initialAngle: 300, closestAngle: 0,
                peakAngularVelocity: 100, durationMS: 90, encoderM1: 9)
        }
        XCTAssertTrue(diagnostics.follows(terminal(), telemetryToken: 0x1235))
        XCTAssertFalse(diagnostics.follows(terminal(), telemetryToken: 0x1234), "ordinary telemetry must already match")
        XCTAssertFalse(diagnostics.follows(terminal(), telemetryToken: 0x1236), "late old diagnostic")
        XCTAssertFalse(diagnostics.follows(terminal(sequence: 0x24), telemetryToken: 0x1235))
        XCTAssertFalse(diagnostics.follows(terminal(mode: 1), telemetryToken: 0x1235))
        XCTAssertFalse(diagnostics.follows(terminal(stage: .stabilizing), telemetryToken: 0x1235))
        XCTAssertFalse(diagnostics.follows(terminal(result: .none), telemetryToken: 0x1235))
        XCTAssertFalse(diagnostics.follows(terminal(token: 0x1235), telemetryToken: 0x1235), "same report token")
        XCTAssertFalse(diagnostics.follows(terminal(token: 0x1236), telemetryToken: 0x1235), "backwards")
        XCTAssertFalse(diagnostics.follows(terminal(token: 0x122e), telemetryToken: 0x1235), "token gap exceeds six")
        let wrapped = try XCTUnwrap(BalanceWire.parseRecoveryDiagnostics(Array(withCRC {
            $0[6] = 0; $0[7] = 0
        })))
        XCTAssertTrue(wrapped.follows(terminal(token: 0xffff), telemetryToken: 0))
    }

    func testRecoveryAuthorizationRequiresNewMatchingResultAndFreshBalancingState() throws {
        let record = try XCTUnwrap(BalanceWire.parseRecoveryReport(Array(bytes(
            "a55a01832302341204020000b20cd8ff0b0297042b00ce4d"))))
        var expectation = RecoveryExpectation(sequence: 0x23, mode: .selfRise, sentToken: 0x1230, sentAt: 10)
        XCTAssertTrue(expectation.matches(record, currentToken: 0x1234, now: 11.2))
        XCTAssertFalse(expectation.matches(record, currentToken: 0x123b, now: 11.2))
        XCTAssertFalse(expectation.matches(record, currentToken: 0x1234, now: 12.6))
        XCTAssertFalse(RecoveryExpectation(sequence: 0x24, mode: .selfRise, sentToken: 0x1230, sentAt: 10)
                       .matches(record, currentToken: 0x1234, now: 11.2))
        XCTAssertFalse(RecoveryExpectation(sequence: 0x23, mode: .probe, sentToken: 0x1230, sentAt: 10)
                       .matches(record, currentToken: 0x1234, now: 11.2))
        XCTAssertFalse(RecoveryExpectation(sequence: 0x23, mode: .selfRise, sentToken: 0x1234, sentAt: 10)
                       .matches(record, currentToken: 0x1234, now: 11.2))

        func ordinary(_ state: BalanceState, heartbeat: Bool, token: UInt16 = 0x1234) throws -> BalanceTelemetry {
            var packet = telemetry
            packet[4] = 0x24
            packet[6] = UInt8(truncatingIfNeeded: token)
            packet[7] = UInt8(token >> 8)
            packet[8] = state.rawValue
            packet[9] = 0
            packet[35] = heartbeat ? 4 : 0
            let crc = BalanceWire.crc16(packet.prefix(38))
            packet[38] = UInt8(truncatingIfNeeded: crc)
            packet[39] = UInt8(crc >> 8)
            return try XCTUnwrap(BalanceWire.parseTelemetry(Array(packet)))
        }
        let balancing = try ordinary(.balancing, heartbeat: true)
        let rising = try ordinary(.recovering, heartbeat: true)
        XCTAssertEqual(rising.state, .recovering)
        XCTAssertFalse(expectation.permitsTakeover(telemetry: balancing, foreground: true))
        expectation.report = record
        XCTAssertFalse(expectation.permitsTakeover(telemetry: rising, foreground: true))
        XCTAssertFalse(expectation.permitsTakeover(telemetry: try ordinary(.balancing, heartbeat: false), foreground: true))
        XCTAssertFalse(expectation.permitsTakeover(telemetry: try ordinary(.balancing, heartbeat: true, token: 0x1233), foreground: true))
        XCTAssertFalse(expectation.permitsTakeover(telemetry: balancing, foreground: false))
        XCTAssertTrue(expectation.permitsTakeover(telemetry: balancing, foreground: true))
        expectation.canceled = true
        XCTAssertFalse(expectation.permitsTakeover(telemetry: balancing, foreground: true))
        XCTAssertEqual(record.permissions, 0)
        XCTAssertFalse(record.permits(.probe))
    }

    func testRecoveryPermissionAndTokenWrapAreBounded() {
        let report = BalanceRecoveryReport(sequence: 3, mode: 0, token: 0xfffe,
            stage: .idle, result: .none, permissions: 5, initialAngle: 0,
            closestAngle: 0, peakAngularVelocity: 0, durationMS: 0, encoderM1: 0)
        XCTAssertTrue(report.permits(.probe))
        XCTAssertFalse(report.permits(.selfRise))
        XCTAssertTrue(report.permits(.shortBalanceTest))
        XCTAssertTrue(report.nearTelemetryToken(4))
        XCTAssertFalse(report.nearTelemetryToken(5))
    }

    func testDirectCapabilityIsIdleOnlyAndPreservesMixedStream() throws {
        let marker = bytes("a55a0183000034120000000100000000000000000000b98f")
        let parsed = try XCTUnwrap(BalanceWire.parseRecoveryReport(Array(marker)))
        XCTAssertTrue(parsed.isDirect0327)
        XCTAssertEqual(parsed.token, 0x1234)
        XCTAssertEqual(parsed.mode, 0)
        XCTAssertEqual(parsed.stage, .idle)
        XCTAssertTrue(RecoveryMode.allCases.allSatisfy { !parsed.permits($0) })
        var parser = BalanceParser()
        XCTAssertEqual(parser.appendFrames(telemetry + marker).count, 2)
        var legacyParser = BalanceParser()
        XCTAssertEqual(legacyParser.append(telemetry + marker).count, 1)
        for offset in [4, 5, 8, 9, 10] + Array(12..<22) {
            var altered = marker
            altered[offset] = 1
            let crc = BalanceWire.crc16(altered.prefix(22))
            altered[22] = UInt8(truncatingIfNeeded: crc)
            altered[23] = UInt8(crc >> 8)
            XCTAssertNil(BalanceWire.parseRecoveryReport(Array(altered)), "offset \(offset)")
        }
        var old = marker
        old[11] = 0
        let crc = BalanceWire.crc16(old.prefix(22))
        old[22] = UInt8(truncatingIfNeeded: crc)
        old[23] = UInt8(crc >> 8)
        XCTAssertEqual(BalanceWire.parseRecoveryReport(Array(old))?.isDirect0327, false)
    }

    func testAutomaticDirectModesRequireIdleOnlyPayload() throws {
        let original = bytes("a55a0183000034120000000100000000000000000000b98f")
        func changed(_ body: (inout Data) -> Void) -> [UInt8] {
            var frame = original
            body(&frame)
            let crc = BalanceWire.crc16(frame.prefix(22))
            frame[22] = UInt8(truncatingIfNeeded: crc)
            frame[23] = UInt8(crc >> 8)
            return Array(frame)
        }
        for (byte, expected) in [(1, DirectBalanceMode.manual), (2, .automaticSpent),
                                 (3, .automaticWaiting), (4, .automaticBalancing), (5, .automaticRecovering)] {
            let frame = changed { $0[11] = UInt8(byte) }
            let report = try XCTUnwrap(BalanceWire.parseRecoveryReport(frame))
            XCTAssertEqual(report.directMode, expected)
            XCTAssertTrue(report.isDirect0327)
            XCTAssertFalse(report.permits(.selfRise))
            XCTAssertNil(BalanceWire.parseRecoveryReport(changed {
                $0[11] = UInt8(byte); $0[10] = 2
            }))
        }
        XCTAssertNil(BalanceWire.parseRecoveryReport(changed { $0[11] = 6 }))
        XCTAssertNil(BalanceWire.parseRecoveryReport(changed { $0[11] = 4; $0[8] = 1 }))
    }

    func testDirectAndRecoveryOfficialDefaultsRemainDistinct() {
        let direct = BalanceConfig.direct0327
        XCTAssertTrue(direct.isValidForDirect0327)
        XCTAssertEqual(direct.values, [1913, 185, 580, 95, 0])
        XCTAssertEqual(direct.angleKi, 0)
        XCTAssertEqual(direct.directions, 0x08)
        XCTAssertEqual(BalanceConfig.official.directions, 0x4b)
        var edited = direct
        edited.zeroAngle = -100
        edited.directions = 0x4b
        edited.angleKp = 1400
        XCTAssertTrue(edited.isValidForDirect0327)
        edited.directions |= 0x20
        XCTAssertFalse(edited.isValidForDirect0327)
        edited = direct
        edited.angleKi = 2
        XCTAssertTrue(edited.isValid)
        XCTAssertFalse(edited.isValidForDirect0327)
    }

    func testOfficialGainProfileMarkerAndPackedConfiguration() throws {
        let official = BalanceConfig.official
        XCTAssertTrue(official.isOfficial)
        XCTAssertTrue(official.isValid)
        XCTAssertEqual(official.values, [1913, 210, 700, 100, 0])
        XCTAssertEqual(official.directions, 0x4b)
        XCTAssertEqual(official.angleKi, 0)
        XCTAssertFalse(BalanceConfig().isOfficial)
        XCTAssertEqual(BalanceConfig().values, [65, 350, 5, 30, 0])
        XCTAssertTrue(BalanceConfig().officialValues.isEmpty)
        XCTAssertTrue(official.pidValues.isEmpty)

        var changed = official
        changed.angleKi = 10
        XCTAssertEqual(UInt16(bitPattern: changed.officialValues[0]), 0xa779)
        XCTAssertEqual(BalanceWire.command(.configureOfficial, sequence: 0x23, token: 0x1234,
                                           flag: 0x4b, values: changed.officialValues),
                       bytes("a55a010c234b341279a7d200bc0264000000d061"))
        XCTAssertEqual(BalanceWire.configuration(.configureOfficial, flag: 0x4b,
                                                 values: changed.officialValues), changed)
        for ki in BalanceConfig.angleKiOptions {
            var value = official
            value.angleKi = ki
            XCTAssertEqual(BalanceWire.configuration(.configureOfficial, flag: value.directions,
                                                     values: value.officialValues), value)
        }

        // The direction marker applies only to ordinary telemetry. The profile
        // is explicit in the parsed config and never leaks into direction bits.
        func report(markOfficial: Bool, values: [Int16], kiSlot: UInt8) -> BalanceTelemetry? {
            var frame = telemetry
            frame[5] = 0x4b | (markOfficial ? 0x80 : 0)
            for (index, word) in values.enumerated() {
                let bits = UInt16(bitPattern: word)
                frame[24 + index * 2] = UInt8(truncatingIfNeeded: bits)
                frame[25 + index * 2] = UInt8(bits >> 8)
            }
            frame[35] = (frame[35] & 0x1f) | (kiSlot << 5)
            let crc = BalanceWire.crc16(frame.prefix(38))
            frame[38] = UInt8(truncatingIfNeeded: crc)
            frame[39] = UInt8(crc >> 8)
            return BalanceWire.parseTelemetry(Array(frame))
        }
        let new = try XCTUnwrap(report(markOfficial: true, values: official.values, kiSlot: 1))
        XCTAssertEqual(new.config, official)
        XCTAssertTrue(new.supportsAngleKi)
        XCTAssertEqual(try XCTUnwrap(report(markOfficial: true, values: official.values, kiSlot: 7)).config.angleKi, 12)
        XCTAssertNil(report(markOfficial: false, values: official.values, kiSlot: 1))
        let old = try XCTUnwrap(report(markOfficial: false, values: BalanceConfig().values, kiSlot: 3))
        XCTAssertEqual(old.config, BalanceConfig())
    }

    func testOfficialGainRangesAndLegacyEncodingRemainDistinct() {
        let official = BalanceConfig.official
        var lower = official
        lower.angleKp = 50; lower.angleKd = 0; lower.speedKp = 0; lower.speedKi = 0; lower.zeroAngle = -500
        XCTAssertTrue(lower.isValid)
        var upper = official
        upper.angleKp = 2000; upper.angleKd = 1200; upper.speedKp = 2500; upper.speedKi = 1000
        upper.zeroAngle = 500; upper.angleKi = 12
        XCTAssertTrue(upper.isValid)
        XCTAssertEqual(BalanceWire.configuration(.configureOfficial, flag: 0x4b, values: upper.officialValues), upper)
        for invalid in [[49, 210, 700, 100, 0], [2001, 210, 700, 100, 0],
                        [1913, 1201, 700, 100, 0], [1913, 210, 2501, 100, 0],
                        [1913, 210, 700, 1001, 0], [1913, 210, 700, 100, 501],
                        [1913 | (3 << 12), 210, 700, 100, 0]] {
            XCTAssertNil(BalanceWire.configuration(.configureOfficial, flag: 0x4b,
                                                     values: invalid.map(Int16.init)))
        }
        XCTAssertNil(BalanceWire.configuration(.configureOfficial, flag: 0xcb, values: official.officialValues))
        XCTAssertTrue(BalanceWire.command(.configure, sequence: 1, token: 2,
                                          flag: 0x4b, values: official.values).isEmpty)
        XCTAssertTrue(BalanceWire.command(.configurePID, sequence: 1, token: 2,
                                          flag: 0x4b, values: official.pidValues).isEmpty)
        XCTAssertTrue(BalanceWire.command(.configureOfficial, sequence: 1, token: 2,
                                          flag: 0x4b, values: BalanceConfig().officialValues).isEmpty)
    }

    func testCommandValidationAndConfirmation() {
        XCTAssertTrue(BalanceWire.command(.arm, sequence: 1, token: 9).isEmpty)
        XCTAssertEqual(BalanceWire.command(.arm, sequence: 1, token: 9, flag: 0xa5).count, 20)
        XCTAssertTrue(BalanceWire.command(.arm, sequence: 1, token: 9, flag: 0xa5,
                                          values: [1]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.drive, sequence: 1, token: 9, values: [1001]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.drive, sequence: 1, token: 9, values: [1, 2, 3]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.configure, sequence: 1, token: 9,
                                          flag: 0x80, values: [65, 350, 5, 30, 0]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.configure, sequence: 1, token: 9,
                                          values: [65, 2001, 5, 30, 0]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.jog, sequence: 1, token: 9,
                                          flag: 0xa5, values: [3, 1]).isEmpty)
        XCTAssertTrue(BalanceWire.command(.jog, sequence: 1, token: 9,
                                          flag: 0xa5, values: [1, 0]).isEmpty)
        XCTAssertEqual(BalanceWire.command(.disarm, sequence: 1, token: 0).count, 20)
        XCTAssertEqual(BalanceWire.command(.drive, sequence: 1, token: 9,
                                           values: [-1000, 1000]).count, 20)
    }

    func testTelemetryGoldenVector() throws {
        var parser = BalanceParser()
        let packet = try XCTUnwrap(parser.append(telemetry).first)
        XCTAssertEqual(packet, BalanceTelemetry(
            sequence: 0xfe, token: 0x1234, state: .balancing, faultCode: 0,
            batteryMV: 11850, angle: -1234, angularVelocity: 345,
            encoderM1: 10, encoderM2: -11, pwmM1: 513, pwmM2: -514,
            config: BalanceConfig(angleKp: 65, angleKd: 350, speedKp: 5, speedKi: 30,
                                  zeroAngle: -250, directions: 0x18, angleKi: 0),
            calibrationProgress: 100, flags: 5, droppedFrames: 0x4567
        ))
        XCTAssertTrue(packet.canArm)
        XCTAssertFalse(packet.canJog)
        XCTAssertTrue(packet.heartbeatValid)
    }

    func testEveryFragmentBoundaryAndMultipleFrames() {
        for split in 0..<telemetry.count {
            var parser = BalanceParser()
            XCTAssertTrue(parser.append(telemetry.prefix(split)).isEmpty, "split \(split)")
            XCTAssertEqual(parser.append(telemetry.dropFirst(split)).count, 1, "split \(split)")
        }

        var parser = BalanceParser()
        let frames = parser.append(telemetry + telemetry + telemetry.prefix(3))
        XCTAssertEqual(frames.count, 2)
        XCTAssertEqual(parser.append(telemetry.dropFirst(3)).count, 1)
    }

    func testMalformedFramesRecoverIncludingOverlappingHeader() {
        var parser = BalanceParser()
        var corrupted = telemetry
        corrupted[15] ^= 0x80
        let noise = Data(repeating: 0xa5, count: 4096) + bytes("a55a02a55a01ff")
        XCTAssertTrue(parser.append(noise + corrupted).isEmpty)
        // A valid header starts within a truncated candidate frame, requiring
        // CRC rejection and byte-by-byte resynchronization.
        XCTAssertEqual(parser.append(telemetry.prefix(15) + telemetry).count, 1)
        XCTAssertEqual(parser.append(telemetry).count, 1)
    }

    func testInvalidSemanticsAndReset() {
        var invalid = telemetry
        invalid[8] = 200
        let crc = BalanceWire.crc16(invalid.prefix(38))
        invalid[38] = UInt8(truncatingIfNeeded: crc)
        invalid[39] = UInt8(truncatingIfNeeded: crc >> 8)
        var parser = BalanceParser()
        XCTAssertTrue(parser.append(invalid).isEmpty)
        XCTAssertTrue(parser.append(telemetry.prefix(25)).isEmpty)
        parser.reset()
        XCTAssertTrue(parser.append(telemetry.dropFirst(25)).isEmpty)
        XCTAssertEqual(parser.append(telemetry).count, 1)
    }

    func testIdleLinkHasNoDeviceAndCannotSend() async {
        await MainActor.run {
            let link = BalanceLink()
            XCTAssertTrue(link.endpoints.isEmpty)
            XCTAssertEqual(link.status, .disconnected)
            XCTAssertFalse(link.send(BalanceWire.command(.drive, sequence: 0, token: 0, values: [1000, 1000])))
            XCTAssertFalse(link.send(BalanceWire.command(.emergencyStop, sequence: 1, token: 0)))
            link.disconnect()
            XCTAssertEqual(link.status, .disconnected)
        }
    }

    @MainActor
    private func waitUntil(_ label: String, _ predicate: () -> Bool,
                           file: StaticString = #filePath, line: UInt = #line) async throws {
        for _ in 0..<100 {
            if predicate() { return }
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        XCTFail("deadline: \(label)", file: file, line: line)
        throw PTYTestError.deadline
    }

    private enum PTYTestError: Error { case deadline }

    /// A locally created pseudo-terminal exercises the POSIX transport, without
    /// enumerating Bluetooth devices or connecting to any physical equipment.
    @MainActor
    func testSerialLoopbackAndImmediateReconnect() async throws {
        var master: Int32 = -1
        var slave: Int32 = -1
        var path = [CChar](repeating: 0, count: 1024)
        try XCTSkipUnless(openpty(&master, &slave, &path, nil, nil) == 0, "PTY unavailable")
        defer {
            if master >= 0 { Darwin.close(master) }
            if slave >= 0 { Darwin.close(slave) }
        }
        let endpoint = BalanceEndpoint.serial(path: String(cString: path))
        Darwin.close(slave)
        slave = -1
        XCTAssertEqual(fcntl(master, F_SETFL, O_NONBLOCK), 0)
        let link = BalanceLink(endpoints: [endpoint])
        var received = Data()
        link.onBytes = { received.append($0) }
        link.connect(endpoint)
        try await waitUntil("connect") { link.status.isConnected }

        let payload = Data([0xa5, 0x5a, 0x11, 0x13, 0x00, 0xff, 0x0a, 0x0d])
        XCTAssertEqual(payload.withUnsafeBytes { Darwin.write(master, $0.baseAddress!, $0.count) },
                       payload.count)
        try await waitUntil("receive binary") { received.count >= payload.count }
        XCTAssertEqual(received, payload)
        let command = BalanceWire.command(.drive, sequence: 1, token: 9, values: [17, -100])
        XCTAssertTrue(link.send(command))
        var fromApp = Data()
        try await waitUntil("read sent command") {
            var buffer = [UInt8](repeating: 0, count: 1024)
            let size = buffer.withUnsafeMutableBytes { Darwin.read(master, $0.baseAddress!, $0.count) }
            if size > 0 { fromApp.append(contentsOf: buffer.prefix(size)) }
            return fromApp.count >= command.count
        }
        XCTAssertEqual(fromApp, command)

        // Reconnect immediately, before the DispatchSource cancellation handler
        // has closed the previous exclusive descriptor.
        received.removeAll()
        link.disconnect()
        link.connect(endpoint)
        try await waitUntil("reconnect") { link.status.isConnected }
        XCTAssertEqual(payload.withUnsafeBytes { Darwin.write(master, $0.baseAddress!, $0.count) },
                       payload.count)
        try await waitUntil("receive after reconnect") { received.count >= payload.count }
        XCTAssertEqual(received, payload)
        Darwin.close(master)
        master = -1
        try await waitUntil("EOF failure") {
            if case .failed = link.status { return true }
            return false
        }
        XCTAssertFalse(link.send(command))
        link.disconnect()
    }
}
