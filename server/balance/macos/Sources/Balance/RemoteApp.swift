import AppKit
import SwiftUI

@main
struct GienahBalanceApp: App {
    @StateObject private var model = BalanceRemote()

    var body: some Scene {
        Window("Gienah 平衡车遥控器", id: "balance") {
            Dashboard(model: model)
                .frame(minWidth: 880, minHeight: 620)
                .preferredColorScheme(.dark)
                .onAppear {
                    NSApp.activate(ignoringOtherApps: true)
                }
        }
        .defaultSize(width: 980, height: 670)
        .windowResizability(.contentMinSize)
        .commands {
            CommandGroup(replacing: .newItem) {}
            CommandGroup(before: .appTermination) {
                Button("原地驻留") { model.stopMotion() }
                    .keyboardShortcut("0", modifiers: [.command])
                Button("紧急停机") { model.emergencyStop() }
                    .keyboardShortcut(".", modifiers: [.command, .shift])
                    .disabled(!model.connected)
            }
        }
    }
}

private let canvas = Color(red: 0.055, green: 0.072, blue: 0.092)
private let panel = Color(red: 0.088, green: 0.114, blue: 0.142)
private let recessed = Color(red: 0.042, green: 0.060, blue: 0.080)
private let separator = Color(red: 0.17, green: 0.22, blue: 0.27)
private let ink = Color(red: 0.92, green: 0.95, blue: 0.97)
private let muted = Color(red: 0.58, green: 0.65, blue: 0.72)
private let accent = Color(red: 0.20, green: 0.85, blue: 0.74)
private let caution = Color(red: 0.98, green: 0.71, blue: 0.33)
private let danger = Color(red: 0.96, green: 0.35, blue: 0.38)

private struct Dashboard: View {
    @ObservedObject var model: BalanceRemote
    @State private var eventMonitor: Any?

    private var live: BalanceTelemetry? { model.isFresh ? model.telemetry : nil }

    var body: some View {
        VStack(spacing: 0) {
            headerBar
                .padding(.horizontal, 20)
                .padding(.vertical, 14)
            Divider().overlay(separator)

            HStack(alignment: .top, spacing: 16) {
                driveCockpit
                    .frame(minWidth: 380, idealWidth: 420, maxWidth: 460, maxHeight: .infinity)
                telemetryCockpit
                    .frame(minWidth: 420, maxWidth: .infinity, maxHeight: .infinity)
            }
            .padding(18)
            .frame(maxWidth: .infinity, maxHeight: .infinity)

            footerBar
        }
        .background(canvas)
        .foregroundStyle(ink)
        .tint(accent)
        .onAppear { installKeyboardMonitor() }
        .onDisappear {
            model.windowDidResignActive()
            if let eventMonitor { NSEvent.removeMonitor(eventMonitor) }
            eventMonitor = nil
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didResignActiveNotification)) { _ in
            model.windowDidResignActive()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.willTerminateNotification)) { _ in
            model.windowDidResignActive()
        }
    }

    private var headerBar: some View {
        HStack(spacing: 12) {
            Image(systemName: "gyroscope")
                .font(.system(size: 22, weight: .semibold))
                .foregroundStyle(accent)
                .frame(width: 40, height: 40)
                .background(panel, in: RoundedRectangle(cornerRadius: 10))
                .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(separator))

            VStack(alignment: .leading, spacing: 2) {
                Text("Gienah 平衡车蓝牙遥控")
                    .font(.system(size: 18, weight: .semibold))
                HStack(spacing: 6) {
                    Circle().fill(stateColor).frame(width: 7, height: 7)
                    Text(model.stateLabel)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(stateColor)
                }
            }

            Spacer(minLength: 12)

            Picker("蓝牙设备", selection: $model.selectedID) {
                if model.endpoints.isEmpty {
                    Text("未发现蓝牙设备").tag("")
                }
                ForEach(model.endpoints) { ep in
                    Text("\(ep.name) · \(ep.detail)").tag(ep.id)
                }
            }
            .labelsHidden()
            .frame(width: 245)
            .disabled(model.connected || model.connecting)

            Button {
                model.refreshEndpoints(autoConnect: false)
            } label: {
                Image(systemName: "arrow.clockwise")
                    .frame(width: 20, height: 20)
            }
            .buttonStyle(.bordered)
            .help("刷新蓝牙设备列表")
            .disabled(model.connecting)

            Button(model.connected || model.connecting || model.keepingAlive ? "断开" : "连接") {
                model.toggleConnection()
            }
            .buttonStyle(.borderedProminent)
            .tint(model.connected || model.connecting || model.keepingAlive ? separator : accent)
            .foregroundStyle(model.connected || model.connecting || model.keepingAlive ? ink : canvas)
            .disabled(model.endpoints.isEmpty && !model.connected && !model.connecting && !model.keepingAlive)

            StatusPill(label: model.linkLabel, color: linkColor)

            Button(action: model.emergencyStop) {
                Label("急停", systemImage: "exclamationmark.octagon.fill")
                    .font(.system(size: 12, weight: .bold))
            }
            .buttonStyle(.borderedProminent)
            .tint(danger)
            .foregroundStyle(.white)
            .disabled(!model.connected)
            .help("紧急切断电机输出（⌘⇧.）")
        }
    }

    private var driveCockpit: some View {
        ConsolePanel(spacing: 14) {
            HStack {
                VStack(alignment: .leading, spacing: 3) {
                    Text("方向与摇杆控制")
                        .font(.system(size: 16, weight: .semibold))
                    Text(model.connected ? "拖动摇杆、按住方向按钮或按 W A S D / 方向键即可行驶" : "连接 BT04-A 后即可直接控制")
                        .font(.system(size: 11))
                        .foregroundStyle(muted)
                }
                Spacer()
                Text(model.activeCommand.label)
                    .font(.system(size: 13, weight: .bold, design: .monospaced))
                    .foregroundStyle(model.activeCommand == .stop ? ink : accent)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .background(recessed, in: Capsule())
                    .overlay(Capsule().strokeBorder(model.activeCommand == .stop ? separator : accent.opacity(0.7)))
            }

            // Direct non-scrolling 2D virtual joystick pad
            JoystickPad(
                vector: model.requestedVector,
                activeCommand: model.activeCommand,
                enabled: model.connected,
                onChange: model.setJoystick,
                onEnd: model.releaseJoystick
            )
            .frame(maxWidth: .infinity)
            .frame(height: 248)

            // Press-and-hold D-Pad buttons + instant stop
            HStack(spacing: 8) {
                HoldDirectionButton(title: "前进", icon: "arrow.up", active: isForwardActive, enabled: model.connected,
                                    onPress: { model.setDirectionButton(DriveVector(forward: 1, turn: 0)) },
                                    onRelease: { model.setDirectionButton(nil) })
                HoldDirectionButton(title: "后退", icon: "arrow.down", active: isBackwardActive, enabled: model.connected,
                                    onPress: { model.setDirectionButton(DriveVector(forward: -1, turn: 0)) },
                                    onRelease: { model.setDirectionButton(nil) })
                HoldDirectionButton(title: "左转", icon: "arrow.turn.up.left", active: isLeftActive, enabled: model.connected,
                                    onPress: { model.setDirectionButton(DriveVector(forward: 0, turn: -1)) },
                                    onRelease: { model.setDirectionButton(nil) })
                HoldDirectionButton(title: "右转", icon: "arrow.turn.up.right", active: isRightActive, enabled: model.connected,
                                    onPress: { model.setDirectionButton(DriveVector(forward: 0, turn: 1)) },
                                    onRelease: { model.setDirectionButton(nil) })
                Button(action: model.stopMotion) {
                    VStack(spacing: 3) {
                        Image(systemName: "pause.circle.fill").font(.system(size: 14, weight: .bold))
                        Text("驻留").font(.system(size: 11, weight: .semibold))
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 7)
                    .background(recessed, in: RoundedRectangle(cornerRadius: 8))
                    .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(separator))
                }
                .buttonStyle(.plain)
            }

            Divider().overlay(separator)

            HStack {
                HStack(spacing: 5) {
                    Keycap(label: "W", active: model.pressedKeys.contains(13) || model.pressedKeys.contains(126))
                    Keycap(label: "A", active: model.pressedKeys.contains(0) || model.pressedKeys.contains(123))
                    Keycap(label: "S", active: model.pressedKeys.contains(1) || model.pressedKeys.contains(125))
                    Keycap(label: "D", active: model.pressedKeys.contains(2) || model.pressedKeys.contains(124))
                    Text("/ 方向键 · Space 刹车")
                        .font(.system(size: 11))
                        .foregroundStyle(muted)
                }
                Spacer()
                Toggle("快速转向", isOn: $model.fastTurnEnabled)
                    .toggleStyle(.switch)
                    .controlSize(.small)
                    .font(.system(size: 11, weight: .medium))
            }
        }
    }

    private var isForwardActive: Bool {
        matches(model.activeCommand, [.forward, .forwardLeft, .forwardRight])
    }
    private var isBackwardActive: Bool {
        matches(model.activeCommand, [.backward, .backwardLeft, .backwardRight])
    }
    private var isLeftActive: Bool {
        switch model.activeCommand {
        case .left, .forwardLeft, .backwardLeft: return true
        default: return false
        }
    }
    private var isRightActive: Bool {
        switch model.activeCommand {
        case .right, .forwardRight, .backwardRight: return true
        default: return false
        }
    }
    private func matches(_ cmd: DriveCommand, _ list: [DriveCommand]) -> Bool {
        list.contains(cmd)
    }

    private var telemetryCockpit: some View {
        ConsolePanel(spacing: 14) {
            HStack {
                Text("实时姿态与动力遥测")
                    .font(.system(size: 16, weight: .semibold))
                Spacer()
                Text(model.isFresh ? "10 Hz 实时 · 已收 \(model.rxPackets) 帧" : "等待遥测帧…")
                    .font(.system(size: 11, weight: .medium, design: .monospaced))
                    .foregroundStyle(model.isFresh ? accent : muted)
            }

            HStack(spacing: 0) {
                VStack(alignment: .leading, spacing: 14) {
                    ValueMetric(
                        title: "机身倾角",
                        value: live.map { String(format: "%+.2f", Double($0.angle) / 100.0) },
                        unit: "°",
                        primary: true
                    )
                    ValueMetric(
                        title: "俯仰角速度",
                        value: live.map { String(format: "%+.1f", Double($0.angularVelocity) / 10.0) },
                        unit: "°/s",
                        primary: false
                    )
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                TiltGauge(angle: live.map { Double($0.angle) / 100.0 })
                    .frame(width: 150, height: 132)

                Divider().overlay(separator).frame(height: 108)

                VStack(alignment: .leading, spacing: 14) {
                    ValueMetric(
                        title: "电池电压 VM",
                        value: live.map { String(format: "%.2f", Double($0.batteryMV) / 1000.0) },
                        unit: "V",
                        primary: true
                    )
                    ValueMetric(
                        title: "发送指令",
                        value: model.connected ? model.activeCommand.wireASCII : nil,
                        unit: "",
                        primary: false
                    )
                }
                .padding(.leading, 16)
                .frame(maxWidth: .infinity, alignment: .leading)
            }

            Divider().overlay(separator)

            HStack {
                Text("机身倾角波形")
                    .font(.system(size: 12, weight: .semibold))
                Spacer()
                Text("最近 15 秒")
                    .font(.system(size: 11))
                    .foregroundStyle(muted)
            }
            AngleChart(points: model.history)
                .frame(minHeight: 145, maxHeight: .infinity)

            Divider().overlay(separator)

            HStack {
                Text("左右轮编码器与 PWM 输出")
                    .font(.system(size: 12, weight: .semibold))
                Spacer()
                Text("40 ms 计数窗口")
                    .font(.system(size: 11))
                    .foregroundStyle(muted)
            }
            WheelRow(title: "M1 · 右轮", count: live?.encoderM1, pwm: live?.pwmM1)
            WheelRow(title: "M2 · 左轮", count: live?.encoderM2, pwm: live?.pwmM2)
        }
    }

    private var footerBar: some View {
        HStack(spacing: 8) {
            Image(systemName: model.noticeIsError ? "exclamationmark.triangle.fill" : "bolt.horizontal.circle.fill")
                .foregroundStyle(model.noticeIsError ? caution : accent)
            Text(model.notice)
                .font(.system(size: 11))
                .foregroundStyle(model.noticeIsError ? caution : muted)
                .lineLimit(1)
            Spacer()
            Text("BT04-A SPP · 9600 8N1 · 自动重连长连接")
                .font(.system(size: 10, weight: .medium, design: .monospaced))
                .foregroundStyle(muted)
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 9)
        .background(recessed)
        .overlay(alignment: .top) { Rectangle().fill(separator).frame(height: 1) }
    }

    private var linkColor: Color {
        switch model.status {
        case .connected: return accent
        case .connecting, .reconnecting: return caution
        case .failed: return danger
        case .disconnected: return muted
        }
    }

    private var stateColor: Color {
        guard model.connected else { return muted }
        guard let live else { return accent }
        switch live.state {
        case .balancing, .linkLost: return accent
        case .fault: return live.faultCode == 4 ? caution : danger
        default: return caution
        }
    }

    private func installKeyboardMonitor() {
        guard eventMonitor == nil else { return }
        eventMonitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp]) { event in
            let pressed = event.type == .keyDown
            if pressed {
                let commandModifiers = event.modifierFlags.intersection([.command, .control, .option, .shift])
                if commandModifiers == [.command, .shift], event.keyCode == 47 {
                    model.emergencyStop()
                    return nil
                }
                let blockingModifiers = event.modifierFlags.intersection([.command, .control, .option])
                guard blockingModifiers.isEmpty, !(NSApp.keyWindow?.firstResponder is NSTextView) else {
                    return event
                }
                if event.isARepeat && event.keyCode == 49 {
                    return nil
                }
            }
            return model.handleKey(event.keyCode, pressed: pressed) ? nil : event
        }
    }
}

private struct HoldDirectionButton: View {
    let title: String
    let icon: String
    let active: Bool
    let enabled: Bool
    let onPress: () -> Void
    let onRelease: () -> Void
    @State private var holding = false

    var body: some View {
        VStack(spacing: 3) {
            Image(systemName: icon).font(.system(size: 14, weight: .bold))
            Text(title).font(.system(size: 11, weight: .semibold))
        }
        .foregroundStyle(active ? canvas : (enabled ? ink : muted))
        .frame(maxWidth: .infinity)
        .padding(.vertical, 7)
        .background(active ? accent : recessed, in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(active ? accent : separator))
        .contentShape(RoundedRectangle(cornerRadius: 8))
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { _ in
                    guard enabled, !holding else { return }
                    holding = true
                    onPress()
                }
                .onEnded { _ in
                    if holding {
                        holding = false
                        onRelease()
                    }
                }
        )
        .onChange(of: enabled) { _, isEnabled in
            if !isEnabled && holding {
                holding = false
                onRelease()
            }
        }
    }
}

private struct JoystickPad: View {
    let vector: DriveVector
    let activeCommand: DriveCommand
    let enabled: Bool
    let onChange: (DriveVector) -> Void
    let onEnd: () -> Void

    var body: some View {
        GeometryReader { proxy in
            let side = min(proxy.size.width, proxy.size.height, 248)
            let radius = (side - 28) * 0.5
            let knobSize = side * 0.25
            let travel = radius - knobSize * 0.45
            let center = CGPoint(x: proxy.size.width * 0.5, y: proxy.size.height * 0.5)
            let knobOffset = CGSize(width: vector.turn * travel, height: -vector.forward * travel)

            ZStack {
                Circle()
                    .fill(recessed)
                    .frame(width: radius * 2, height: radius * 2)
                Circle()
                    .strokeBorder(activeCommand == .stop ? separator : accent.opacity(0.65), lineWidth: 1.5)
                    .frame(width: radius * 2, height: radius * 2)
                Circle()
                    .strokeBorder(separator.opacity(0.65), style: StrokeStyle(lineWidth: 1, dash: [3, 6]))
                    .frame(width: radius * 1.25, height: radius * 1.25)
                Circle()
                    .strokeBorder(separator.opacity(0.8), lineWidth: 1)
                    .frame(width: travel * 0.32 * 2, height: travel * 0.32 * 2)

                Path { path in
                    path.move(to: CGPoint(x: center.x - radius + 14, y: center.y))
                    path.addLine(to: CGPoint(x: center.x + radius - 14, y: center.y))
                    path.move(to: CGPoint(x: center.x, y: center.y - radius + 14))
                    path.addLine(to: CGPoint(x: center.x, y: center.y + radius - 14))
                }
                .stroke(separator.opacity(0.6), style: StrokeStyle(lineWidth: 1, dash: [4, 5]))

                if activeCommand != .stop {
                    Path { path in
                        path.move(to: center)
                        path.addLine(to: CGPoint(x: center.x + knobOffset.width, y: center.y + knobOffset.height))
                    }
                    .stroke(accent.opacity(0.75), style: StrokeStyle(lineWidth: 3, lineCap: .round))
                }

                Text("前").offset(y: -radius + 14)
                Text("后").offset(y: radius - 14)
                Text("左").offset(x: -radius + 14)
                Text("右").offset(x: radius - 14)

                Circle()
                    .fill(enabled ? (activeCommand == .stop ? accent.opacity(0.22) : accent.opacity(0.38)) : separator)
                    .frame(width: knobSize, height: knobSize)
                    .overlay(Circle().strokeBorder(enabled ? accent : muted.opacity(0.5), lineWidth: 2))
                    .overlay(Circle().fill(enabled ? accent : muted).frame(width: 10, height: 10))
                    .shadow(color: activeCommand == .stop ? .clear : accent.opacity(0.35), radius: 10)
                    .offset(knobOffset)
            }
            .font(.system(size: 11, weight: .semibold))
            .foregroundStyle(muted)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .contentShape(Rectangle())
            .highPriorityGesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { value in
                        let dx = (value.location.x - center.x) / max(1, travel)
                        let dy = (center.y - value.location.y) / max(1, travel)
                        let mag = hypot(dx, dy)
                        let scale = max(1.0, mag)
                        onChange(DriveVector(forward: dy / scale, turn: dx / scale))
                    }
                    .onEnded { _ in
                        onEnd()
                    }
            )
        }
    }
}

private struct ConsolePanel<Content: View>: View {
    var spacing: CGFloat = 13
    @ViewBuilder var content: Content
    var body: some View {
        VStack(alignment: .leading, spacing: spacing) { content }
            .padding(18)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .background(panel, in: RoundedRectangle(cornerRadius: 13))
            .overlay(RoundedRectangle(cornerRadius: 13).strokeBorder(separator.opacity(0.75)))
    }
}

private struct StatusPill: View {
    var label: String
    var color: Color
    var body: some View {
        HStack(spacing: 6) {
            Circle().fill(color).frame(width: 7, height: 7)
            Text(label).font(.system(size: 11, weight: .semibold)).fixedSize()
        }
        .foregroundStyle(color)
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(color.opacity(0.12), in: Capsule())
    }
}

private struct Keycap: View {
    let label: String
    let active: Bool
    var body: some View {
        Text(label)
            .font(.system(size: 11, weight: .bold, design: .monospaced))
            .foregroundStyle(active ? canvas : ink)
            .frame(width: 26, height: 25)
            .background(active ? accent : recessed, in: RoundedRectangle(cornerRadius: 5))
            .overlay(RoundedRectangle(cornerRadius: 5).strokeBorder(active ? accent : separator))
    }
}

private struct ValueMetric: View {
    let title: String
    let value: String?
    let unit: String
    let primary: Bool
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.system(size: 11, weight: .medium)).foregroundStyle(muted)
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                Text(value ?? "—")
                    .font(.system(size: primary ? 23 : 16, weight: .semibold, design: .monospaced))
                    .foregroundStyle(value == nil ? muted : ink)
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
                if !unit.isEmpty {
                    Text(unit).font(.system(size: 10, weight: .medium)).foregroundStyle(muted)
                }
            }
        }
    }
}

private struct TiltGauge: View {
    let angle: Double?

    var body: some View {
        Canvas { context, size in
            let base = CGPoint(x: size.width * 0.50, y: size.height * 0.76)
            let radius = size.height * 0.65
            var arc = Path()
            arc.addArc(center: base, radius: radius, startAngle: .degrees(-150), endAngle: .degrees(-30), clockwise: false)
            context.stroke(arc, with: .color(separator), lineWidth: 1)
            for degree in stride(from: -60, through: 60, by: 15) {
                let rad = Double(degree - 90) * .pi / 180
                let length = degree.isMultiple(of: 30) ? 8.0 : 4.0
                var tick = Path()
                tick.move(to: CGPoint(x: base.x + cos(rad) * radius, y: base.y + sin(rad) * radius))
                tick.addLine(to: CGPoint(x: base.x + cos(rad) * (radius - length), y: base.y + sin(rad) * (radius - length)))
                context.stroke(tick, with: .color(muted.opacity(0.65)), lineWidth: 1)
            }
            var center = Path()
            center.move(to: CGPoint(x: base.x, y: base.y + 15))
            center.addLine(to: CGPoint(x: base.x, y: base.y - radius + 11))
            context.stroke(center, with: .color(muted.opacity(0.45)), style: StrokeStyle(lineWidth: 1, dash: [3, 4]))
            let clamped = max(-65, min(65, angle ?? 0))
            var vehicle = context
            vehicle.translateBy(x: base.x, y: base.y)
            vehicle.rotate(by: .degrees(clamped))
            let bodyColor = angle == nil ? muted.opacity(0.5) : abs(angle ?? 0) > 35 ? danger : accent
            vehicle.fill(Path(roundedRect: CGRect(x: -10, y: -64, width: 20, height: 65), cornerRadius: 5), with: .color(bodyColor))
            vehicle.fill(Path(roundedRect: CGRect(x: -5, y: -57, width: 10, height: 10), cornerRadius: 2), with: .color(recessed))
            context.fill(Path(ellipseIn: CGRect(x: base.x - 14, y: base.y - 14, width: 28, height: 28)), with: .color(recessed))
            context.stroke(Path(ellipseIn: CGRect(x: base.x - 14, y: base.y - 14, width: 28, height: 28)), with: .color(bodyColor), lineWidth: 2)
            context.fill(Path(ellipseIn: CGRect(x: base.x - 4, y: base.y - 4, width: 8, height: 8)), with: .color(bodyColor))
        }
    }
}

private struct AngleChart: View {
    let points: [AnglePoint]

    var body: some View {
        GeometryReader { geometry in
            let maxAngle = max(5, points.map { abs($0.degrees) }.max() ?? 0)
            let scale = ceil(maxAngle / 5) * 5
            HStack(spacing: 8) {
                VStack(alignment: .trailing) {
                    Text(String(format: "+%.0f°", scale))
                    Spacer()
                    Text("0°")
                    Spacer()
                    Text(String(format: "−%.0f°", scale))
                }
                .font(.system(size: 10, weight: .medium, design: .monospaced))
                .foregroundStyle(muted)
                .frame(width: 38)

                ZStack {
                    RoundedRectangle(cornerRadius: 7).fill(recessed)
                    Canvas { context, size in
                        let pad: CGFloat = 6
                        let width = size.width - pad * 2
                        let height = size.height - pad * 2
                        for step in 0...4 {
                            let y = pad + height * CGFloat(step) / 4
                            var line = Path()
                            line.move(to: CGPoint(x: pad, y: y))
                            line.addLine(to: CGPoint(x: size.width - pad, y: y))
                            context.stroke(line, with: .color(separator.opacity(step == 2 ? 1 : 0.5)),
                                           style: StrokeStyle(lineWidth: 1, dash: step == 2 ? [] : [3, 4]))
                        }
                        guard !points.isEmpty else { return }
                        var line = Path()
                        let offset = max(0, 150 - points.count)
                        for (index, point) in points.enumerated() {
                            let x = pad + width * CGFloat(offset + index) / 149
                            let y = pad + height * CGFloat((scale - point.degrees) / (2 * scale))
                            let pos = CGPoint(x: x, y: y)
                            if index == 0 { line.move(to: pos) } else { line.addLine(to: pos) }
                            if index == points.count - 1 {
                                context.fill(Path(ellipseIn: CGRect(x: x - 3, y: y - 3, width: 6, height: 6)),
                                             with: .color(accent))
                            }
                        }
                        context.stroke(line, with: .color(accent), style: StrokeStyle(lineWidth: 1.8, lineJoin: .round))
                    }
                    if points.isEmpty {
                        Text("连接后实时绘制机身倾角波形")
                            .font(.system(size: 11))
                            .foregroundStyle(muted)
                    }
                }
            }
            .frame(width: geometry.size.width, height: geometry.size.height)
        }
    }
}

private struct WheelRow: View {
    let title: String
    let count: Int16?
    let pwm: Int16?

    var body: some View {
        HStack(spacing: 9) {
            Text(title)
                .font(.system(size: 12, weight: .semibold, design: .monospaced))
                .frame(width: 78, alignment: .leading)
            HStack(spacing: 4) {
                Text("转速").font(.system(size: 11)).foregroundStyle(muted)
                Text(count.map { String(format: "%+d", Int($0)) } ?? "—")
                    .font(.system(size: 12, weight: .medium, design: .monospaced))
                    .frame(width: 44, alignment: .trailing)
            }
            Divider().overlay(separator).frame(height: 14)
            GeometryReader { proxy in
                let width = proxy.size.width
                let fraction = max(-1.0, min(1.0, Double(pwm ?? 0) / 1000.0))
                let barWidth = abs(fraction) * width / 2
                ZStack {
                    RoundedRectangle(cornerRadius: 3).fill(recessed)
                    RoundedRectangle(cornerRadius: 3).fill(fraction < 0 ? caution : accent)
                        .frame(width: barWidth, height: 8)
                        .offset(x: fraction < 0 ? -barWidth / 2 : barWidth / 2)
                    Rectangle().fill(muted.opacity(0.6)).frame(width: 1, height: 12)
                }
            }
            .frame(height: 12)
            Text(pwm.map { String(format: "%+.1f%%", Double($0) / 10.0) } ?? "—")
                .font(.system(size: 12, weight: .medium, design: .monospaced))
                .frame(width: 56, alignment: .trailing)
        }
    }
}
