import AppKit
import SwiftUI

@main
struct GienahBalanceApp: App {
    @StateObject private var model = BalanceRemote()

    var body: some Scene {
        Window("Gienah Balance", id: "balance") {
            Dashboard(model: model)
                .frame(minWidth: 910, minHeight: 660)
                .preferredColorScheme(.dark)
                .onAppear {
                    if CommandLine.arguments.contains("--demo") {
                        model.setDemo(true)
                    }
                }
        }
        .defaultSize(width: 1070, height: 760)
        .windowResizability(.contentMinSize)
        .commands {
            CommandGroup(replacing: .newItem) {}
            CommandGroup(before: .appTermination) {
                Button("驾驶归零") { model.stopMotion() }
                    .keyboardShortcut("0", modifiers: [.command])
                Button("急停") { model.emergencyStop() }
                    .keyboardShortcut(".", modifiers: [.command, .shift])
                    .disabled(!model.connected)
            }
        }
    }
}

private let canvas = Color(red: 0.056, green: 0.075, blue: 0.094)
private let panel = Color(red: 0.086, green: 0.114, blue: 0.140)
private let recessed = Color(red: 0.045, green: 0.066, blue: 0.087)
private let separator = Color(red: 0.17, green: 0.22, blue: 0.26)
private let ink = Color(red: 0.91, green: 0.94, blue: 0.96)
private let muted = Color(red: 0.60, green: 0.67, blue: 0.72)
private let accent = Color(red: 0.23, green: 0.82, blue: 0.73)
private let caution = Color(red: 0.98, green: 0.70, blue: 0.35)
private let danger = Color(red: 0.97, green: 0.37, blue: 0.39)

private enum Confirmation: Identifiable, Equatable {
    case arm, direct0327Arm, disarm, calibrate, jog(Int, Int, JogMode), recover(RecoveryMode)

    var id: String {
        switch self {
        case .arm: return "arm"
        case .direct0327Arm: return "direct0327Arm"
        case .disarm: return "disarm"
        case .calibrate: return "calibrate"
        case .recover(let mode): return "recover-\(mode.rawValue)"
        case .jog(let wheel, let direction, let mode): return "jog-\(wheel)-\(direction)-\(mode.durationMS)"
        }
    }
    var title: String {
        switch self {
        case .arm, .direct0327Arm: return "启动平衡？"
        case .disarm: return "解除使能？"
        case .calibrate: return "重新静态校准？"
        case .recover(let mode): return mode == .selfRise ? "启动平衡？" : "确认单次\(mode.title)？"
        case .jog: return "确认小车已可靠架空？"
        }
    }
    var detail: String {
        switch self {
        case .arm:
            return "确认后立即尝试启用平衡。保持车身接近直立、双轮着地，人和线缆远离轮胎，保持防倒、防窜软限位并准备断电。"
        case .direct0327Arm:
            return "0327 直立平衡要求双轮着地、车身接近直立。倒地时保持锁定。确认后电机会立即出力。保持防倒、防窜软限位，人和线缆远离轮胎，准备断电。"
        case .disarm:
            return "电机会停止主动平衡，并取消本次自动启动或扶正恢复。请先扶住小车，防止其倾倒。"
        case .calibrate:
            return "请保持小车静止，固定机身，直到校准完成。"
        case .recover(let mode):
            if mode == .selfRise { return balanceStartDetail }
            let duration = mode == .probe ? "单次最多 100 ms" : "单次最多 0.5 秒"
            return "\(duration)。双轮着地，人和线缆远离轮胎，保持防倒、防窜软限位并准备断电。反馈不一致时先检查，异常立即急停。"
        case .jog(let wheel, let direction, let mode):
            let duration = mode == .observation ? "3 秒" : "\(mode.durationMS) ms"
            let watch = mode == .observation ? "保持本窗口在前台，随时可急停。" : ""
            return "M\(wheel) 单轮\(direction > 0 ? "正向" : "反向")\(mode.title)，目标 PWM \(mode.permille / 10)%，最长 \(duration)。确认两轮可靠架空，手和线缆远离车轮。\(watch)"
        }
    }
    private var balanceStartDetail: String {
        "确认后在 5 秒内满足条件才会执行一次；启动有动力，车身会移动。离开窗口或断开立即取消。双轮着地，人和线缆远离轮胎，保持防倒、防窜软限位并准备断电。反馈不一致时先检查。"
    }

    var buttonTitle: String {
        switch self {
        case .arm, .direct0327Arm: return "确认启动"
        case .disarm: return "解除使能"
        case .calibrate: return "开始校准"
        case .recover(let mode): return mode == .selfRise ? "确认启动" : "确认并执行一次"
        case .jog: return "确认架空并点动"
        }
    }
}

private struct Dashboard: View {
    @ObservedObject var model: BalanceRemote
    @State private var confirmation: Confirmation?
    @State private var eventMonitor: Any?

    private var live: BalanceTelemetry? { model.isFresh ? model.telemetry : nil }

    var body: some View {
        ZStack {
            VStack(spacing: 0) {
                header
                    .padding(.horizontal, 22)
                    .padding(.vertical, 17)
                Divider().overlay(separator)
                statusBar
                    .padding(.horizontal, 22)
                    .padding(.vertical, 13)
                Divider().overlay(separator)
                ScrollView {
                    VStack(spacing: 16) {
                        if let frame = live, frame.state == .fault, !model.faultSamples.isEmpty {
                            FaultTracePanel(samples: model.faultSamples, telemetry: frame,
                                            faultLabel: model.faultLabel ?? model.stateLabel)
                        }
                        if model.page == .drive {
                            HStack(alignment: .top, spacing: 16) {
                                drivePanel.frame(minWidth: 335, idealWidth: 410, maxWidth: .infinity)
                                telemetryPanel.frame(minWidth: 395, idealWidth: 534, maxWidth: .infinity)
                            }
                        } else if model.page == .tuning {
                            HStack(alignment: .top, spacing: 16) {
                                tuningPanel.frame(minWidth: 405, idealWidth: 520, maxWidth: .infinity)
                                setupPanel.frame(minWidth: 325, idealWidth: 410, maxWidth: .infinity)
                            }
                        } else {
                            HStack(alignment: .top, spacing: 16) {
                                recoveryPanel.frame(minWidth: 335, idealWidth: 410, maxWidth: .infinity)
                                telemetryPanel.frame(minWidth: 395, idealWidth: 534, maxWidth: .infinity)
                            }
                        }
                    }
                    .padding(22)
                    .frame(maxWidth: 1500)
                    .frame(maxWidth: .infinity)
                }
                footer
            }
            .disabled(confirmation != nil)
            .accessibilityHidden(confirmation != nil)
            if let action = confirmation {
                Color.black.opacity(0.62)
                    .ignoresSafeArea()
                    .accessibilityHidden(true)
                confirmationPanel(action)
                    .zIndex(1)
            }
        }
        .background(canvas)
        .foregroundStyle(ink)
        .tint(accent)
        .onAppear {
            model.setActive(NSApp.isActive)
            installKeyboardMonitor()
        }
        .onDisappear {
            loseFocus()
            if let eventMonitor { NSEvent.removeMonitor(eventMonitor) }
            eventMonitor = nil
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didResignActiveNotification)) { _ in
            loseFocus()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.didResignKeyNotification)) { _ in
            loseFocus()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.willMiniaturizeNotification)) { _ in
            loseFocus()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            model.setActive(NSApp.keyWindow != nil)
        }
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.didBecomeKeyNotification)) { _ in
            model.setActive(NSApp.isActive)
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.willTerminateNotification)) { _ in
            loseFocus()
        }
    }

    private func confirmationPanel(_ action: Confirmation) -> some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack(spacing: 12) {
                Image(systemName: action == .arm ? "lock.open" : "exclamationmark.triangle.fill")
                    .font(.system(size: 19, weight: .semibold))
                    .foregroundStyle(action == .arm ? accent : caution)
                    .frame(width: 34, height: 34)
                    .background(recessed, in: RoundedRectangle(cornerRadius: 9))
                    .accessibilityHidden(true)
                Text(action.title)
                    .font(.system(size: 18, weight: .semibold))
            }
            Text(action.detail)
                .font(.system(size: 13))
                .foregroundStyle(ink)
                .lineSpacing(4)
                .fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 9) {
                Button {
                    confirmation = nil
                    model.emergencyStop()
                } label: {
                    Label("急停", systemImage: "exclamationmark.octagon.fill")
                }
                .tint(danger)
                .buttonStyle(.bordered)
                .disabled(!model.connected)
                Spacer()
                Button("取消") { confirmation = nil }
                    .keyboardShortcut(.cancelAction)
                Button(action.buttonTitle) { execute(action) }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(.borderedProminent)
                    .tint(action == .disarm ? danger : accent)
                    .foregroundStyle(canvas)
            }
            .controlSize(.regular)
        }
        .padding(22)
        .frame(width: 430)
        .background(panel, in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(separator))
        .accessibilityElement(children: .contain)
        .accessibilityLabel(action.title)
        .accessibilityAddTraits(.isModal)
    }

    private func loseFocus() {
        confirmation = nil
        model.setActive(false)
    }

    private var header: some View {
        HStack(spacing: 14) {
            Image(systemName: "gyroscope")
                .font(.system(size: 26, weight: .medium))
                .foregroundStyle(accent)
                .frame(width: 44, height: 44)
                .background(panel, in: RoundedRectangle(cornerRadius: 12))
                .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(separator))
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                Text("Gienah Balance").font(.system(size: 20, weight: .semibold))
                Text("YB-BST01  /  STM32F103C8")
                    .font(.system(size: 10, weight: .medium, design: .monospaced))
                    .foregroundStyle(muted)
            }
            Spacer(minLength: 15)
            Picker("模式", selection: Binding(get: { model.demoMode },
                                                set: { model.setDemo($0) })) {
                Label("实车", systemImage: "dot.radiowaves.left.and.right").tag(false)
                Label("本地演示", systemImage: "play.rectangle").tag(true)
            }
            .labelsHidden()
            .pickerStyle(.segmented)
            .frame(width: 174)
            if model.demoMode {
                Label("仅本地模拟", systemImage: "shield.checkered")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(caution)
                    .frame(minWidth: 84)
            } else {
                Picker("设备", selection: $model.selectedID) {
                    Text("选择设备").tag("")
                    ForEach(model.endpoints) { endpoint in
                        Text(endpoint.name + " · " + endpoint.detail).tag(endpoint.id)
                    }
                }
                .labelsHidden()
                .frame(minWidth: 135, idealWidth: 180, maxWidth: 205)
                .disabled(model.connected || model.connecting)
                Button {
                    model.refreshEndpoints()
                } label: {
                    Image(systemName: "arrow.clockwise").frame(width: 18, height: 22)
                }
                .buttonStyle(.bordered)
                .help("刷新已配对的经典蓝牙和串口设备")
                .accessibilityLabel("刷新设备列表")
                .disabled(model.connecting)
                Button(model.connecting ? "取消" : model.connected ? "断开" : "连接") {
                    model.toggleConnection()
                }
                .buttonStyle(.borderedProminent)
                .tint(model.connected || model.connecting ? separator : accent)
                .foregroundStyle(model.connected || model.connecting ? ink : canvas)
                .disabled(model.selectedID.isEmpty && !model.connected && !model.connecting)
            }
            StatusPill(label: model.linkLabel, color: linkColor)
        }
    }

    private var statusBar: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack(spacing: 12) {
                Picker("页面", selection: Binding(get: { model.page }, set: { model.setPage($0) })) {
                    Label("驾驶", systemImage: "steeringwheel").tag(RemotePage.drive)
                    Label("标定与调参", systemImage: "slider.horizontal.3").tag(RemotePage.tuning)
                    Label(model.isDirect0327 ? "直立检查" : "起身检查", systemImage: "arrow.up.to.line").tag(RemotePage.recovery)
                }
                .labelsHidden()
                .pickerStyle(.segmented)
                .frame(width: 300)
                Spacer()
                HStack(spacing: 7) {
                    Circle().fill(stateColor).frame(width: 8, height: 8)
                    Text(model.stateLabel).font(.system(size: 12, weight: .semibold))
                    if live?.state == .calibrating, let progress = live?.calibrationProgress {
                        Text("\(progress)%").font(.system(size: 12, design: .monospaced)).foregroundStyle(muted)
                    }
                }
                .accessibilityElement(children: .combine)
                if model.waitingForBalance {
                    Button(action: model.cancelBalanceStart) {
                        Label("取消等待", systemImage: "xmark.circle")
                            .font(.system(size: 12, weight: .semibold))
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(caution)
                    .foregroundStyle(canvas)
                } else {
                    Button {
                        // Capture the mode before presenting confirmation. A
                        // missing recovery permission is never a legacy fallback.
                        if model.startBalanceUsesRecovery {
                            present(.recover(.selfRise))
                        } else {
                            present(model.isDirect0327 ? .direct0327Arm : .arm)
                        }
                    } label: {
                        Label(model.startBalanceButtonTitle, systemImage: "lock.open")
                            .font(.system(size: 12, weight: .semibold))
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(accent)
                    .foregroundStyle(canvas)
                    .disabled(!model.canStartBalance)
                    .help(model.balanceStartHint)
                }
                Button {
                    present(.disarm)
                } label: {
                    Label("解除使能", systemImage: "lock")
                        .font(.system(size: 12, weight: .medium))
                }
                .buttonStyle(.bordered)
                .disabled(!model.connected)
                Button(action: model.emergencyStop) {
                    Label("急停", systemImage: "exclamationmark.octagon.fill")
                        .font(.system(size: 12, weight: .bold))
                        .padding(.horizontal, 4)
                }
                .buttonStyle(.borderedProminent)
                .tint(danger)
                .foregroundStyle(canvas)
                .disabled(!model.connected)
                .help("立即关闭电机输出，可能导致车体倾倒。⌘⇧.")
            }
            if model.waitingForBalance || model.isDirect0327 {
                HStack(spacing: 8) {
                    if model.waitingForBalance { ProgressView().controlSize(.small) }
                    Text(model.balanceStartHint)
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(caution)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                }
                .accessibilityElement(children: .combine)
            }
        }
        .controlSize(.regular)
    }

    private var linkColor: Color {
        if model.demoMode { return caution }
        switch model.status {
        case .failed: return danger
        case .connecting: return caution
        case .connected: return model.isFresh ? accent : caution
        case .disconnected: return muted
        }
    }

    private var stateColor: Color {
        guard let live else { return muted }
        switch live.state {
        case .fault: return model.automaticRecoveryWarning != nil ? caution : danger
        case .balancing: return accent
        case .calibrating, .linkLost, .jogging, .recovering: return caution
        case .locked: return muted
        }
    }

    private var drivePanel: some View {
        ConsolePanel {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 5) {
                    Text("驾驶控制").font(.system(size: 17, weight: .semibold))
                    Text(model.canDrive ? "松手回中，保持原地平衡" :
                        model.waitingForBalance ? "正在等待启动条件" :
                        model.balanceStartHint.isEmpty ? "启动平衡后可驾驶" : model.balanceStartHint)
                        .font(.system(size: 11)).foregroundStyle(muted)
                }
                Spacer()
                Label(model.canDrive ? "可操控" :
                        model.automaticRecoveryWarning != nil ? "等待扶正" : "未使能",
                      systemImage: model.canDrive ? "lock.open" :
                        model.automaticRecoveryWarning != nil ? "exclamationmark.triangle" : "lock")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(model.canDrive ? accent : model.automaticRecoveryWarning != nil ? caution : muted)
            }
            JoystickPad(vector: model.requestedVector, enabled: model.canDrive,
                        onChange: model.setJoystick, onEnd: model.releaseJoystick)
                .frame(maxWidth: .infinity)
                .frame(height: 243)
                .padding(.top, 3)
            HStack(spacing: 14) {
                CommandMetric(title: "前进目标", value: model.commandVector.forward)
                Divider().overlay(separator).frame(height: 36)
                CommandMetric(title: "右转目标", value: model.commandVector.turn)
            }
            .padding(12)
            .background(recessed, in: RoundedRectangle(cornerRadius: 9))
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("驾驶目标上限").font(.system(size: 12, weight: .medium))
                    Spacer()
                    Text("\(Int(model.speedLimit * 100))%").font(.system(size: 13, weight: .semibold, design: .monospaced))
                }
                Slider(value: $model.speedLimit, in: 0.1...1, step: 0.05)
                    .accessibilityLabel("驾驶目标上限")
                    .accessibilityValue("\(Int(model.speedLimit * 100))%")
            }
            Divider().overlay(separator)
            HStack(spacing: 6) {
                Keycap(label: "W")
                Keycap(label: "A")
                Keycap(label: "S")
                Keycap(label: "D")
                Text("或方向键").font(.system(size: 11)).foregroundStyle(muted)
                Spacer()
                Button(action: model.stopMotion) {
                    HStack(spacing: 5) {
                        Image(systemName: "dot.scope")
                        Text("回中")
                        Text("Space")
                            .font(.system(size: 10, weight: .medium, design: .monospaced))
                            .foregroundStyle(muted)
                    }
                }
                .buttonStyle(.bordered)
            }
        }
    }

    private var telemetryPanel: some View {
        ConsolePanel {
            HStack {
                Text("小车遥测").font(.system(size: 17, weight: .semibold))
                Spacer()
                Text(model.isFresh ? "10 Hz · 实时" : "无实时数据")
                    .font(.system(size: 10, weight: .medium, design: .monospaced))
                    .foregroundStyle(model.isFresh ? accent : muted)
            }
            HStack(spacing: 0) {
                VStack(alignment: .leading, spacing: 15) {
                    ValueMetric(title: "机身倾角", value: live.map { String(format: "%+.2f", Double($0.angle) / 100) },
                                unit: "°", primary: true)
                    ValueMetric(title: "角速度", value: live.map { String(format: "%+.1f", Double($0.angularVelocity) / 10) },
                                unit: "°/s", primary: false)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                TiltGauge(angle: live.map { Double($0.angle) / 100 })
                    .frame(width: 157, height: 139)
                Divider().overlay(separator).frame(height: 114)
                VStack(alignment: .leading, spacing: 15) {
                    ValueMetric(title: "动力电压 VM", value: live.map { String(format: "%.2f", Double($0.batteryMV) / 1000) },
                                unit: "V", primary: true)
                        .help("测量底板 VM 电源。仅接 USB 时，读数不代表电池电压。")
                    ValueMetric(title: "丢弃命令", value: live.map { "\($0.droppedFrames)" },
                                unit: "帧", primary: false)
                }
                .padding(.leading, 16)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(.top, 5)
            Divider().overlay(separator)
            HStack {
                Text("倾角曲线").font(.system(size: 12, weight: .semibold))
                Spacer()
                Text("最近 15 s").font(.system(size: 11)).foregroundStyle(muted)
            }
            AngleChart(points: model.isFresh ? model.history : [])
                .frame(height: 135)
                .accessibilityLabel("最近十五秒的机身倾角曲线")
                .accessibilityValue(live.map { String(format: "%.2f 度", Double($0.angle) / 100) } ?? "无数据")
            Divider().overlay(separator)
            HStack {
                Text("轮组反馈").font(.system(size: 12, weight: .semibold))
                Spacer()
                Text("计数周期 40 ms").font(.system(size: 11)).foregroundStyle(muted)
            }
            WheelRow(title: wheelTitle(1), count: live?.encoderM1, pwm: live?.pwmM1)
            WheelRow(title: wheelTitle(2), count: live?.encoderM2, pwm: live?.pwmM2)
        }
    }

    private func wheelTitle(_ wheel: Int) -> String {
        guard let live else { return "M\(wheel)" }
        let m1OnLeft = live.config.directions & 0x40 != 0
        return "M\(wheel) · \((wheel == 1) == m1OnLeft ? "左轮" : "右轮")"
    }

    @ViewBuilder private var recoveryPanel: some View {
        if model.isDirect0327 {
            direct0327Panel
        } else {
            recoveryControlsPanel
        }
    }

    private var direct0327Panel: some View {
        ConsolePanel(spacing: 12) {
            HStack {
                Text("0327 直立检查").font(.system(size: 17, weight: .semibold))
                Spacer()
                StatusPill(label: model.recoveryCapabilityFresh ? "直立模式" : "等待状态",
                           color: model.recoveryCapabilityFresh ? accent : muted)
            }
            Label(model.directMode == .automaticRecovering ?
                  (model.automaticRecoveryWarning ?? "扶正可能自动出力 · 等待恢复状态") +
                    "。解除使能或急停可取消恢复。" :
                  model.directMode == .automaticWaiting ?
                  "车端正在等待旧版自动启动条件。解除使能可取消本次机会。" :
                  model.directMode == .automaticBalancing ?
                  "新版电池冷启动收到有效姿态即可能出力，倾斜时也会转动。保持软限位，随时可急停。" :
                  "接近直立后手动启动，电机会立即出力。",
                  systemImage: "exclamationmark.triangle.fill")
                .font(.system(size: 12, weight: .medium)).foregroundStyle(caution)
                .fixedSize(horizontal: false, vertical: true)
            Text(model.balanceStartHint).font(.system(size: 11)).foregroundStyle(muted)
                .fixedSize(horizontal: false, vertical: true)
            Divider().overlay(separator)
            Text("原厂 X 轴 · 角度 PD / 速度 PI")
                .font(.system(size: 12, weight: .semibold))
            Text("默认方向 0x08 · M1 右、M2 左 · 两路电机正号")
            if let live {
                let code = String(format: "%02X", live.config.directions)
                Text("当前方向 0x\(code) · \(wheelTitle(1)) / \(wheelTitle(2))")
            }
            Text("M1  PA3 PWM · PB12/13 · PA6/7 编码器")
            Text("M2  PA2 PWM · PB14/15 · PB6/7 编码器")
            Text("默认计数 TIM3、−TIM4，B 相按原厂接法翻转。")
            Divider().overlay(separator)
            Text("保持防倒、防窜软限位。人和线缆远离轮胎，准备断电。反馈不一致时先检查编码器。")
                .fixedSize(horizontal: false, vertical: true)
        }
        .font(.system(size: 11))
        .foregroundStyle(muted)
    }

    private var recoveryControlsPanel: some View {
        ConsolePanel(spacing: 12) {
            HStack {
                Text("起身检查").font(.system(size: 17, weight: .semibold))
                Spacer()
                StatusPill(label: model.recoveryCapabilityFresh ? "起身能力已确认" : "待确认能力",
                           color: model.recoveryCapabilityFresh ? accent : muted)
            }
            Label("右轮信号尚待核实，信号不一致时先检查编码器。", systemImage: "exclamationmark.triangle.fill")
                .font(.system(size: 12, weight: .medium)).foregroundStyle(caution)
            if !model.waitingForBalance {
                Text(model.balanceStartHint)
                    .font(.system(size: 11)).foregroundStyle(muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Text("上方「启动平衡」会自动选择起身或平衡方式；启动有动力，车身会移动。")
                .font(.system(size: 11)).foregroundStyle(muted)
                .fixedSize(horizontal: false, vertical: true)
            Divider().overlay(separator)
            HStack(alignment: .top, spacing: 12) {
                VStack(alignment: .leading, spacing: 6) {
                    Button("起身试探") { present(.recover(.probe)) }
                        .buttonStyle(.bordered)
                        .disabled(!model.canRecover(.probe))
                    Text("单次 ≤100 ms").font(.system(size: 11)).foregroundStyle(muted)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                VStack(alignment: .leading, spacing: 6) {
                    Button("原地短测") { present(.recover(.shortBalanceTest)) }
                        .buttonStyle(.bordered)
                        .disabled(!model.canRecover(.shortBalanceTest))
                    Text("单次 ≤0.5 秒").font(.system(size: 11)).foregroundStyle(muted)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            if let report = model.currentRecoveryReport ?? model.recoveryReport {
                Divider().overlay(separator)
                recoveryResult(report, current: model.currentRecoveryReport != nil)
                if let diagnostics = model.currentRecoveryDiagnostics,
                   model.currentRecoveryReport != nil,
                   diagnostics.sequence == report.sequence, diagnostics.mode == report.mode {
                    recoveryDiagnosticsView(diagnostics)
                }
            }
            Text("人和线缆远离轮胎，保持软限位，准备断电。")
                .font(.system(size: 11)).foregroundStyle(muted)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func recoveryResult(_ report: BalanceRecoveryReport, current: Bool) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack {
                Text(current ? "本次起身回执" : "车端最近记录").font(.system(size: 12, weight: .semibold))
                Spacer()
                Text(report.recoveryMode?.title ?? "待机").foregroundStyle(muted)
            }
            Text("\(recoveryStageLabel(report.stage)) · \(report.result.label)")
                .foregroundStyle(report.result.rawValue >= 4 ? caution : ink)
            Text("起始 \(String(format: "%+.2f°", Double(report.initialAngle) / 100)) · 最近直立 \(String(format: "%+.2f°", Double(report.closestAngle) / 100))")
            Text("峰值角速度 \(String(format: "%.1f°/s", Double(report.peakAngularVelocity) / 10)) · 时长 \(report.durationMS) ms")
            Text("M1 校正后净计数 \(report.encoderM1)")
            if !current {
                Text("保留记录仅供观察，本次操作等待匹配回执。")
                    .foregroundStyle(muted)
            }
        }
        .font(.system(size: 11))
        .foregroundStyle(muted)
        .accessibilityElement(children: .combine)
    }

    private func recoveryDiagnosticsView(_ diagnostics: BalanceRecoveryDiagnostics) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("本次轮速诊断").font(.system(size: 12, weight: .semibold))
                .foregroundStyle(ink)
            Text("轮速保护 \(wheelStopLabel(diagnostics.wheelStopCode)) · 起转核验\(launchVerificationLabel(diagnostics.launchVerification))")
                .foregroundStyle(diagnostics.wheelStopCode != 0 || diagnostics.launchVerification == 1 ? caution : muted)
            let window = diagnostics.firstDeviationMS == 0 ? "最后 40 ms" : "首次偏差 \(diagnostics.firstDeviationMS) ms"
            Text("\(window) · M1 \(diagnostics.m1Window) / M2 \(diagnostics.m2Window) 计数")
            Text("M2 净计数 \(diagnostics.m2Net) · 边沿 \(diagnostics.m2Edges)")
            Text(String(format: "最大请求 PWM %.1f%%", Double(diagnostics.maxDutyPermille) / 10))
        }
        .font(.system(size: 11))
        .foregroundStyle(muted)
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(recessed, in: RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .combine)
    }

    private func wheelStopLabel(_ code: UInt8) -> String {
        switch code {
        case 1: return "轮速硬限制"
        case 2: return "反向"
        case 3: return "左右差异"
        case 4: return "起转未同步"
        case 5: return "相位或行程证据不足"
        default: return "无"
        }
    }

    private func launchVerificationLabel(_ status: UInt8) -> String {
        switch status {
        case 1: return "已进入，未通过"
        case 2: return "已通过"
        default: return "未进入"
        }
    }

    private func recoveryStageLabel(_ stage: RecoveryStage) -> String {
        switch stage {
        case .idle: return "待机"
        case .lifting: return "起身发力"
        case .approaching: return "接近平衡"
        case .stabilizing: return "稳定确认"
        case .finished: return "结束"
        }
    }

    private var tuningPanel: some View {
        ConsolePanel(spacing: 8) {
            HStack {
                Text("控制参数").font(.system(size: 17, weight: .semibold))
                Spacer()
                StatusPill(label: model.canTune ? "可写入" : "只读", color: model.canTune ? accent : muted)
            }
            let official = model.draft.isOfficial
            Text(model.draftUsesDirect0327 ? "0327 直立 · 角度 PD / 速度 PI" :
                 official ? "0327 起身档 · 官方增益单位" : "旧版增益单位")
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(accent)
            Text("锁定电机后修改，参数掉电恢复默认。")
                .font(.system(size: 11))
                .foregroundStyle(muted)
            VStack(spacing: 9) {
                TuningSlider(title: "角度 Kp", unit: "‰/°", raw: $model.draft.angleKp,
                             range: official ? 50...2000 : 5...200,
                             factor: official ? 0.1 : 1, precision: official ? 1 : 0)
                TuningSlider(title: "角度 Kd", unit: official ? "‰/陀螺原始计数" : "‰/(°/s)",
                             raw: $model.draft.angleKd, range: official ? 0...1200 : 0...2000,
                             factor: official ? 0.001 : 0.01, precision: official ? 3 : 2)
                HStack(alignment: .center) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("角度 Ki").font(.system(size: 12, weight: .semibold))
                        Text(model.draftUsesDirect0327 ? "直立版角度积分固定 0" :
                             model.supportsAngleKi ? "0 = 关闭角度积分" :
                             model.isFresh ? "旧固件未提供角度积分 · Ki = 0" : "等待车端积分能力")
                            .font(.system(size: 10)).foregroundStyle(muted)
                    }
                    Spacer()
                    Picker("角度 Ki", selection: $model.draft.angleKi) {
                        ForEach(BalanceConfig.angleKiOptions, id: \.self) { value in
                            Text("\(value) ‰/(°·s)").tag(value)
                        }
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                    .frame(width: 124)
                    .disabled(!model.supportsAngleKi)
                }
                Divider().overlay(separator)
                TuningSlider(title: "速度 Kp", unit: official ? "‰/双轮计数和" : "°/计数",
                             raw: $model.draft.speedKp, range: official ? 0...2500 : 0...25,
                             factor: 0.01, precision: 2)
                TuningSlider(title: "速度 Ki", unit: official ? "‰/累积计数" : "°/(计数·s)",
                             raw: $model.draft.speedKi, range: official ? 0...1000 : 0...300,
                             factor: 0.001, precision: 3)
                Divider().overlay(separator)
                TuningSlider(title: "直立零点", unit: "°", raw: $model.draft.zeroAngle,
                             range: -500...500, factor: 0.01, precision: 2)
            }
            .disabled(!model.canTune)
            HStack(spacing: 8) {
                Button("载入车端参数", action: model.configurationFromVehicle)
                    .disabled(!model.canTune)
                Button("使用默认值", action: model.loadDefaultConfiguration)
                    .disabled(!model.canTune)
                Spacer()
                Button("写入配置", action: model.applyConfiguration)
                    .buttonStyle(.borderedProminent)
                    .tint(accent)
                    .foregroundStyle(canvas)
                    .disabled(!model.canTune || !model.configDirty || !model.draft.isValid)
            }
            Divider().overlay(separator)
            HStack(spacing: 8) {
                Label(model.demoMode ? "演示预设" : "实车预设", systemImage: "internaldrive")
                    .font(.system(size: 12, weight: .medium))
                Spacer()
                Button("载入草稿", action: model.loadPreset)
                    .disabled(!model.configurationProfileKnown || !model.hasPreset || model.pendingAction != nil)
                Button("保存草稿", action: model.savePreset)
                    .disabled(!model.configurationProfileKnown || !model.draft.isValid || model.pendingAction != nil)
            }
            Text("各固件档位的预设独立保存，点击写入配置才发送。")
                .font(.system(size: 11)).foregroundStyle(muted)
            if model.configDirty || (!model.followingVehicleConfig && !model.isFresh) {
                Label("草稿未生效。写入配置或载入车端参数后才可启用和点动。", systemImage: "circle.dotted")
                    .font(.system(size: 11)).foregroundStyle(caution)
            }
        }
    }

    private var setupPanel: some View {
        ConsolePanel(spacing: 10) {
            HStack {
                Text("方向标定").font(.system(size: 17, weight: .semibold))
                Spacer()
                Image(systemName: "scope").foregroundStyle(muted)
            }
            Text(model.draftUsesDirect0327 ? "平衡轴固定为原厂 X 轴。更改方向后写入配置并重新静态校准。" :
                 "更改轴向或方向后，写入配置并重新静态校准。")
                .font(.system(size: 11)).foregroundStyle(muted)
            VStack(alignment: .leading, spacing: 11) {
                HStack {
                    Text("平衡轴")
                    Spacer()
                    Picker("平衡轴", selection: bitBinding(5)) {
                        Text("X").tag(false)
                        Text("Y").tag(true)
                    }
                    .labelsHidden()
                    .pickerStyle(.segmented)
                    .frame(width: 105)
                    .disabled(model.draftUsesDirect0327)
                }
                Toggle("倾角与角速度反向", isOn: bitBinding(4))
                Toggle("M1 安装在左侧", isOn: bitBinding(6))
                Divider().overlay(separator)
                HStack {
                    VStack(alignment: .leading, spacing: 10) {
                        Text("M1").font(.system(size: 11, weight: .semibold, design: .monospaced))
                        Toggle("电机反向", isOn: bitBinding(0))
                        Toggle("编码器反向", isOn: bitBinding(2))
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    Divider().overlay(separator).frame(height: 78)
                    VStack(alignment: .leading, spacing: 10) {
                        Text("M2").font(.system(size: 11, weight: .semibold, design: .monospaced))
                        Toggle("电机反向", isOn: bitBinding(1))
                        Toggle("编码器反向", isOn: bitBinding(3))
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            .font(.system(size: 12))
            .toggleStyle(.checkbox)
            .disabled(!model.canTune)
            Divider().overlay(separator)
            HStack {
                VStack(alignment: .leading, spacing: 6) {
                    Text("静态校准").font(.system(size: 12, weight: .semibold))
                    if model.automaticBalanceRunning {
                        Text("自动闭环正在运行").font(.system(size: 11)).foregroundStyle(muted)
                    } else if let progress = live?.calibrationProgress {
                        ProgressView(value: Double(progress), total: 100)
                            .tint(accent)
                            .accessibilityLabel("校准完成度")
                            .accessibilityValue("\(progress)%")
                    } else {
                        Text("等待车端状态").font(.system(size: 11)).foregroundStyle(muted)
                    }
                }
                Spacer()
                Button("重新校准") { present(.calibrate) }
                    .disabled(!model.canRecalibrate)
            }
            Divider().overlay(separator)
            HStack {
                Text("台架点动").font(.system(size: 12, weight: .semibold))
                Spacer()
                let duration = model.jogMode == .observation ? "3 秒" : "\(model.jogMode.durationMS) ms"
                Text("\(model.jogMode.permille / 10)% · ≤\(duration)")
                    .font(.system(size: 11, design: .monospaced)).foregroundStyle(caution)
            }
            Picker("点动模式", selection: Binding(
                get: { model.jogMode },
                set: { model.setJogMode($0) }
            )) {
                ForEach(model.supportedJogModes, id: \.self) { mode in
                    let duration = mode == .observation ? "3 秒" : "\(mode.durationMS) ms"
                    Text("\(mode.title) · \(mode.permille / 10)% / \(duration)").tag(mode)
                }
            }
            .pickerStyle(.menu)
            .font(.system(size: 12))
            .disabled(!model.canTune)
            if model.jogMode != .normal {
                Text(model.jogMode == .observation ?
                     "单轮单次，间隔至少 6 秒。保持前台，随时可急停。" : "单轮单次，间隔至少 2 秒。")
                    .font(.system(size: 11)).foregroundStyle(caution)
            }
            ForEach(1...2, id: \.self) { wheel in
                HStack {
                    Text(wheelTitle(wheel)).foregroundStyle(muted)
                    Spacer()
                    Button {
                        present(.jog(wheel, -1, model.jogMode))
                    } label: { Label("反向", systemImage: "arrow.counterclockwise") }
                        .disabled(!model.canJog)
                    Button {
                        present(.jog(wheel, 1, model.jogMode))
                    } label: { Label("正向", systemImage: "arrow.clockwise") }
                        .disabled(!model.canJog)
                }
                .font(.system(size: 12))
            }
            Label("架空车轮后方可执行。先分别验证轮组方向与编码器。", systemImage: "exclamationmark.triangle")
                .font(.system(size: 11))
                .foregroundStyle(caution)
            if let report = model.lastJogReport {
                Divider().overlay(separator)
                jogResult(report)
                if let observation = model.lastObservationReport {
                    observationResult(observation, pulse: report)
                }
            }
        }
    }


    private func jogResult(_ report: BalanceJogReport) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(model.demoMode ? "本次模拟报告" : "本次 MCU 点动报告")
                    .font(.system(size: 12, weight: .semibold))
                Spacer()
                Text("M\(report.wheel) · #\(report.sequence)")
                    .font(.system(size: 11, design: .monospaced)).foregroundStyle(muted)
            }
            Text("目标 \(String(format: "%+.0f%%", Double(report.target) / 10))   ·   持续 \(report.durationMS) ms")
            Text("原始计数 ΔM1 \(report.rawM1)   ΔM2 \(report.rawM2)")
            Text("输出检查 \(report.checkedCycles)/\(report.outputCycles) 周期   ·   最低 VM \(String(format: "%.2f V", Double(report.minimumVM) / 1000))")
            Text("停止时引脚与比较寄存器\(report.outputsZero ? "已确认归零" : "归零未确认") · \(report.expiredNormally ? "正常到期" : "提前结束")")
                .foregroundStyle(report.outputsZero && report.expiredNormally ? muted : caution)
            Text(model.demoMode ? "本地模拟数据。" : "以上为 MCU 侧引脚检查与原始编码器计数，需目视核实车轮动作。")
                .foregroundStyle(muted)
        }
        .font(.system(size: 11))
        .accessibilityElement(children: .combine)
    }

    private func observationResult(_ report: BalanceObservationReport, pulse: BalanceJogReport) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text("A/B 相边沿  A \(report.aEdges) · B \(report.bEdges)   非法跳变 \(report.invalidTransitions)")
            Text("相序  A 先 \(report.forwardTransitions) · B 先 \(report.reverseTransitions)   采样 \(report.durationMS) ms")
            if report.suggestsEncoderCheck(pulse: pulse) {
                Label("编码器信号需检查，请勿启动平衡。", systemImage: "exclamationmark.triangle")
                    .foregroundStyle(caution)
            }
        }
        .font(.system(size: 11))
        .foregroundStyle(muted)
        .accessibilityElement(children: .combine)
    }

    private func bitBinding(_ bit: Int) -> Binding<Bool> {
        Binding(get: { model.draft.directions & (1 << bit) != 0 }, set: { enabled in
            let mask: UInt8 = 1 << bit
            if enabled { model.draft.directions |= mask }
            else { model.draft.directions &= ~mask }
        })
    }

    private var footer: some View {
        HStack(spacing: 9) {
            Image(systemName: model.noticeIsError ? "exclamationmark.triangle.fill" :
                    model.pendingAction != nil ? "clock" : "info.circle")
                .foregroundStyle(model.noticeIsError ? danger : muted)
            Text(model.notice)
                .foregroundStyle(model.noticeIsError ? danger : muted)
                .font(.system(size: 11))
                .lineLimit(2)
            Spacer(minLength: 8)
            if model.demoMode {
                Text("DEMO · 无实车输出").font(.system(size: 10, weight: .semibold, design: .monospaced))
                    .foregroundStyle(caution)
            } else {
                Text("UART3 · 9600 8N1").font(.system(size: 10, weight: .medium, design: .monospaced))
                    .foregroundStyle(muted)
            }
        }
        .padding(.horizontal, 22)
        .padding(.vertical, 11)
        .background(recessed)
        .overlay(alignment: .top) { Rectangle().fill(separator).frame(height: 1) }
    }

    private func installKeyboardMonitor() {
        guard eventMonitor == nil else { return }
        eventMonitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp]) { event in
            let pressed = event.type == .keyDown
            if let action = confirmation {
                // All motion keys stay suppressed while the window-local modal
                // is visible. The main app still owns its key window.
                if pressed && !event.isARepeat {
                    let modifiers = event.modifierFlags.intersection([.command, .control, .shift, .option])
                    if event.keyCode == 47 && modifiers == [.command, .shift] {
                        confirmation = nil
                        model.emergencyStop()
                        return nil
                    }
                    if modifiers.isEmpty && event.keyCode == 53 {
                        confirmation = nil
                        return nil
                    }
                    if modifiers.isEmpty && (event.keyCode == 36 || event.keyCode == 76) {
                        execute(action)
                        return nil
                    }
                }
                if [48, 53].contains(event.keyCode) { return event }
                return nil
            }
            if pressed {
                let modifiers = event.modifierFlags.intersection([.command, .control, .option])
                guard modifiers.isEmpty, !(NSApp.keyWindow?.firstResponder is NSTextView) else { return event }
            }
            return model.handleKey(event.keyCode, pressed: pressed,
                                   repeatEvent: pressed && event.isARepeat) ? nil : event
        }
    }

    private func present(_ action: Confirmation) {
        model.stopMotion()
        confirmation = action
    }

    private func execute(_ action: Confirmation) {
        confirmation = nil
        guard NSApp.isActive, NSApp.keyWindow?.isKeyWindow == true else {
            model.setActive(false)
            return
        }
        switch action {
        case .arm:
            guard !model.isDirect0327 else { return }
            model.arm()
        case .direct0327Arm:
            guard model.isDirect0327 else { return }
            model.arm()
        case .disarm: model.disarm()
        case .calibrate: model.recalibrate()
        case .recover(let mode): model.recover(mode)
        case .jog(let wheel, let direction, let mode): model.jog(wheel: wheel, direction: direction, mode: mode)
        }
    }

}

private struct FaultTracePanel: View {
    let samples: [BalanceFaultSample]
    let telemetry: BalanceTelemetry
    let faultLabel: String
    @State private var expanded = false

    private func angle(_ value: Int16) -> String { String(format: "%+.2f", Double(value) / 100) }
    private func rate(_ value: Int16) -> String { String(format: "%+.1f", Double(value) / 10) }
    private func pwm(_ value: Int16) -> String { String(format: "%+.1f", Double(value) / 10) }

    private func wheel(_ index: Int) -> String {
        let left = (index == 1) == (telemetry.config.directions & 0x40 != 0)
        return "M\(index) · \(left ? "左轮" : "右轮")"
    }

    var body: some View {
        ConsolePanel(spacing: 11) {
            HStack {
                Label("故障前记录", systemImage: "exclamationmark.triangle.fill")
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(danger)
                Spacer()
                Text(faultLabel).font(.system(size: 12, weight: .semibold)).foregroundStyle(danger)
                Text("已收 \(samples.count) / 最多 25")
                    .font(.system(size: 11, design: .monospaced)).foregroundStyle(muted)
            }
            if let sample = samples.first {
                Text(sample.sampleIndex == 0 ? "故障触发样本 · PWM 为关断前上一拍指令" :
                     "最近已收到样本 · 故障前 \(sample.ageMS) ms")
                    .font(.system(size: 11)).foregroundStyle(muted)
                HStack(alignment: .top, spacing: 18) {
                    VStack(alignment: .leading, spacing: 5) {
                        Text("机身姿态").font(.system(size: 11, weight: .medium)).foregroundStyle(muted)
                        Text("倾角 \(angle(sample.rollCD))° · 侧倾 \(angle(sample.pitchCD))°")
                            .font(.system(size: 14, weight: .semibold)).monospacedDigit()
                        Text("角速度 \(rate(sample.gyroDPS10))°/s")
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    ForEach([1, 2], id: \.self) { index in
                        VStack(alignment: .leading, spacing: 5) {
                            Text(wheel(index)).font(.system(size: 11, weight: .medium)).foregroundStyle(muted)
                            Text(String(format: "%+d 计数/40ms", Int(index == 1 ? sample.encoderM1 : sample.encoderM2)))
                                .font(.system(size: 14, weight: .semibold)).monospacedDigit()
                            Text("PWM \(pwm(index == 1 ? sample.pwmM1 : sample.pwmM2))%")
                                .monospacedDigit()
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                .font(.system(size: 12))
                .padding(11)
                .background(recessed, in: RoundedRectangle(cornerRadius: 8))
            }
            HStack {
                let evidence = FaultZeroEvidence.inspect(samples, zeroAngle: telemetry.config.zeroAngle)
                Text(evidence.label + " · 零点 " + angle(telemetry.config.zeroAngle) + "°")
                    .foregroundStyle(evidence == .crossed ? caution : muted)
                Spacer()
                Text("当前 PWM  M1 \(pwm(telemetry.pwmM1))% · M2 \(pwm(telemetry.pwmM2))%")
                    .monospacedDigit()
            }
            .font(.system(size: 11))
            .accessibilityElement(children: .combine)
            DisclosureGroup("故障前轨迹（20 ms 间隔，最长 480 ms）", isExpanded: $expanded) {
                ScrollView(.horizontal) {
                    Grid(alignment: .trailing, horizontalSpacing: 15, verticalSpacing: 8) {
                        GridRow {
                            ForEach(["距故障", "倾角 °", "侧倾 °", "角速 °/s",
                                     "M1 计数", "M2 计数", "M1 PWM %", "M2 PWM %"], id: \.self) {
                                Text($0).foregroundStyle(muted)
                            }
                        }
                        Divider()
                        ForEach(samples.reversed()) { sample in
                            GridRow {
                                Text(sample.sampleIndex == 0 ? "0 ms" : "−\(sample.ageMS) ms")
                                Text(angle(sample.rollCD))
                                Text(angle(sample.pitchCD))
                                Text(rate(sample.gyroDPS10))
                                Text(String(format: "%+d", Int(sample.encoderM1)))
                                Text(String(format: "%+d", Int(sample.encoderM2)))
                                Text(pwm(sample.pwmM1))
                                Text(pwm(sample.pwmM2))
                            }
                            .foregroundStyle(sample.sampleIndex == 0 ? danger : ink)
                            .accessibilityElement(children: .combine)
                        }
                    }
                    .font(.system(size: 11, design: .monospaced))
                    .textSelection(.enabled)
                    .padding(.vertical, 10)
                }
            }
            .font(.system(size: 12, weight: .medium))
        }
    }
}

private struct ConsolePanel<Content: View>: View {
    var spacing: CGFloat = 13
    @ViewBuilder var content: Content
    var body: some View {
        VStack(alignment: .leading, spacing: spacing) { content }
            .padding(18)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(panel, in: RoundedRectangle(cornerRadius: 13))
            .overlay(RoundedRectangle(cornerRadius: 13).strokeBorder(separator.opacity(0.7)))
    }
}

private struct StatusPill: View {
    var label: String
    var color: Color
    var body: some View {
        HStack(spacing: 6) {
            Circle().fill(color).frame(width: 7, height: 7)
            Text(label).font(.system(size: 11, weight: .medium)).fixedSize(horizontal: true, vertical: false)
        }
        .foregroundStyle(color)
        .padding(.horizontal, 9)
        .padding(.vertical, 6)
        .background(color.opacity(0.09), in: Capsule())
        .accessibilityElement(children: .combine)
    }
}

private struct Keycap: View {
    let label: String
    var body: some View {
        Text(label)
            .font(.system(size: 11, weight: .semibold, design: .monospaced))
            .foregroundStyle(muted)
            .frame(width: 25, height: 24)
            .background(recessed, in: RoundedRectangle(cornerRadius: 4))
            .overlay(RoundedRectangle(cornerRadius: 4).strokeBorder(separator))
    }
}

private struct CommandMetric: View {
    let title: String
    let value: Double
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.system(size: 10, weight: .medium)).foregroundStyle(muted)
            Text(String(format: "%+.0f%%", value * 100))
                .font(.system(size: 22, weight: .medium, design: .monospaced))
                .foregroundStyle(value == 0 ? ink : accent)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }
}

private struct ValueMetric: View {
    let title: String
    let value: String?
    let unit: String
    let primary: Bool
    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(title).font(.system(size: 11, weight: .medium)).foregroundStyle(muted)
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                Text(value ?? "—")
                    .font(.system(size: primary ? 23 : 16, weight: .medium, design: .monospaced))
                    .foregroundStyle(value == nil ? muted : ink)
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
                Text(unit).font(.system(size: 10, weight: .medium)).foregroundStyle(muted)
            }
        }
        .accessibilityElement(children: .combine)
    }
}

private struct TuningSlider: View {
    let title: String
    let unit: String
    @Binding var raw: Int16
    let range: ClosedRange<Int16>
    let factor: Double
    let precision: Int

    private func value(_ rawValue: Int16) -> String {
        String(format: "%.*f", precision, Double(rawValue) * factor)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack(alignment: .firstTextBaseline) {
                Text(title).font(.system(size: 12, weight: .semibold))
                Spacer()
                Text(value(raw)).font(.system(size: 19, weight: .medium, design: .monospaced))
                Text(unit).font(.system(size: 10)).foregroundStyle(muted)
                Stepper(title, value: $raw, in: range)
                    .labelsHidden()
                    .controlSize(.small)
                    .accessibilityLabel(title + " 微调")
            }
            HStack {
                Text(value(range.lowerBound)).frame(width: 45, alignment: .leading)
                // A stepped AppKit slider creates one tick per value, up to
                // 2,001 marks for Kd. Round the binding instead and reserve
                // one-unit adjustments for the adjacent stepper.
                Slider(value: Binding(get: { Double(raw) }, set: { raw = Int16($0.rounded()) }),
                       in: Double(range.lowerBound)...Double(range.upperBound))
                    .accessibilityLabel(title)
                    .accessibilityValue(value(raw) + " " + unit)
                Text(value(range.upperBound)).frame(width: 45, alignment: .trailing)
            }
            .font(.system(size: 10, weight: .medium, design: .monospaced))
            .foregroundStyle(muted)
        }
    }
}

private struct JoystickPad: View {
    let vector: DriveVector
    let enabled: Bool
    let onChange: (DriveVector) -> Void
    let onEnd: () -> Void
    @GestureState private var dragging = false

    var body: some View {
        GeometryReader { proxy in
            let side = min(proxy.size.width, proxy.size.height, 270)
            let knob: CGFloat = side * 0.26
            let travel = side * 0.32
            ZStack {
                Circle().fill(recessed).padding(20)
                Circle().strokeBorder(separator, lineWidth: 1).padding(20)
                Circle().strokeBorder(separator.opacity(0.7), style: StrokeStyle(lineWidth: 1, dash: [2, 6]))
                    .padding(side * 0.21)
                Circle().strokeBorder(separator, lineWidth: 1).padding(side * 0.38)
                Path { path in
                    path.move(to: CGPoint(x: side * 0.15, y: side * 0.5))
                    path.addLine(to: CGPoint(x: side * 0.85, y: side * 0.5))
                    path.move(to: CGPoint(x: side * 0.5, y: side * 0.15))
                    path.addLine(to: CGPoint(x: side * 0.5, y: side * 0.85))
                }
                .stroke(separator.opacity(0.7), style: StrokeStyle(lineWidth: 1, dash: [4, 6]))
                ForEach([0, 1, 2, 3], id: \.self) { direction in
                    VStack {
                        Image(systemName: "chevron.up")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(enabled ? accent : muted.opacity(0.6))
                            .padding(.top, 34)
                        Spacer(minLength: 0)
                    }
                    .rotationEffect(.degrees(Double(direction) * 90))
                }
                Circle()
                    .fill(enabled ? accent.opacity(0.22) : separator)
                    .overlay(Circle().strokeBorder(enabled ? accent : muted.opacity(0.5), lineWidth: 1.5))
                    .frame(width: knob, height: knob)
                    .overlay {
                        Circle().fill(enabled ? accent : muted.opacity(0.45))
                            .frame(width: 8, height: 8)
                    }
                    .offset(x: vector.turn * travel, y: -vector.forward * travel)
                Text("前").frame(maxHeight: .infinity, alignment: .top)
                Text("后").frame(maxHeight: .infinity, alignment: .bottom)
                Text("左").frame(maxWidth: .infinity, alignment: .leading)
                Text("右").frame(maxWidth: .infinity, alignment: .trailing)
            }
            .font(.system(size: 11, weight: .semibold))
            .foregroundStyle(muted)
            .frame(width: side, height: side)
            .contentShape(Circle())
            .gesture(DragGesture(minimumDistance: 0)
                .updating($dragging) { _, state, _ in state = true }
                .onChanged { event in
                    let x = (event.location.x - side * 0.5) / travel
                    let y = (side * 0.5 - event.location.y) / travel
                    let magnitude = hypot(x, y)
                    onChange(DriveVector(forward: y / max(1, magnitude),
                                         turn: x / max(1, magnitude)))
                }
                .onEnded { _ in onEnd() })
            .onChange(of: dragging) { _, moving in
                if !moving { onEnd() }
            }
            .onDisappear { onEnd() }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("虚拟驾驶摇杆")
            .accessibilityValue(enabled ? String(format: "前进 %.0f%%，右转 %.0f%%", vector.forward * 100, vector.turn * 100) : "已锁定")
            .accessibilityHint("拖动摇杆驾驶，松手归零，或使用方向键和 W A S D。")
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

private struct TiltGauge: View {
    let angle: Double?

    var body: some View {
        Canvas { context, size in
            let base = CGPoint(x: size.width * 0.50, y: size.height * 0.76)
            let radius = size.height * 0.65
            let start = Angle.degrees(-150)
            let end = Angle.degrees(-30)
            var arc = Path()
            arc.addArc(center: base, radius: radius, startAngle: start,
                       endAngle: end, clockwise: false)
            context.stroke(arc, with: .color(separator), lineWidth: 1)
            for degree in stride(from: -60, through: 60, by: 15) {
                let rad = Double(degree - 90) * .pi / 180
                let length = degree.isMultiple(of: 30) ? 8.0 : 4.0
                var tick = Path()
                tick.move(to: CGPoint(x: base.x + cos(rad) * radius, y: base.y + sin(rad) * radius))
                tick.addLine(to: CGPoint(x: base.x + cos(rad) * (radius - length),
                                        y: base.y + sin(rad) * (radius - length)))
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
            let bodyColor = angle == nil ? muted.opacity(0.5) : abs(angle ?? 0) > 30 ? danger : accent
            vehicle.fill(Path(roundedRect: CGRect(x: -10, y: -67, width: 20, height: 68),
                              cornerRadius: 5), with: .color(bodyColor))
            vehicle.fill(Path(roundedRect: CGRect(x: -5, y: -60, width: 10, height: 10),
                              cornerRadius: 2), with: .color(recessed))
            context.fill(Path(ellipseIn: CGRect(x: base.x - 15, y: base.y - 15, width: 30, height: 30)),
                         with: .color(recessed))
            context.stroke(Path(ellipseIn: CGRect(x: base.x - 15, y: base.y - 15, width: 30, height: 30)),
                           with: .color(bodyColor), lineWidth: 2)
            context.fill(Path(ellipseIn: CGRect(x: base.x - 4, y: base.y - 4, width: 8, height: 8)),
                         with: .color(bodyColor))
        }
        .accessibilityHidden(true)
    }
}

private struct AngleChart: View {
    let points: [AnglePoint]

    var body: some View {
        GeometryReader { geometry in
            let maxAngle = max(5, (points.map { abs($0.degrees) }.max() ?? 0))
            let scale = ceil(maxAngle / 5) * 5
            HStack(spacing: 9) {
                VStack(alignment: .trailing) {
                    Text(String(format: "+%.0f°", scale))
                    Spacer()
                    Text("0°")
                    Spacer()
                    Text(String(format: "−%.0f°", scale))
                }
                .font(.system(size: 10, weight: .medium, design: .monospaced))
                .foregroundStyle(muted)
                .frame(width: 39)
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
                            context.stroke(line, with: .color(separator.opacity(step == 2 ? 1 : 0.55)),
                                           style: StrokeStyle(lineWidth: 1, dash: step == 2 ? [] : [3, 4]))
                        }
                        for step in 1..<6 {
                            let x = pad + width * CGFloat(step) / 6
                            var line = Path()
                            line.move(to: CGPoint(x: x, y: pad))
                            line.addLine(to: CGPoint(x: x, y: size.height - pad))
                            context.stroke(line, with: .color(separator.opacity(0.5)), lineWidth: 1)
                        }
                        guard !points.isEmpty else { return }
                        var line = Path()
                        let offset = 150 - points.count
                        for (index, point) in points.enumerated() {
                            let x = pad + width * CGFloat(offset + index) / 149
                            let y = pad + height * CGFloat((scale - point.degrees) / (2 * scale))
                            let position = CGPoint(x: x, y: y)
                            if index == 0 { line.move(to: position) } else { line.addLine(to: position) }
                            if index == points.count - 1 {
                                context.fill(Path(ellipseIn: CGRect(x: x - 3, y: y - 3, width: 6, height: 6)),
                                             with: .color(accent))
                            }
                        }
                        context.stroke(line, with: .color(accent), style: StrokeStyle(lineWidth: 1.7, lineJoin: .round))
                    }
                    if points.isEmpty {
                        Text("等待遥测样本").font(.system(size: 11)).foregroundStyle(muted)
                            .padding(7).background(recessed, in: RoundedRectangle(cornerRadius: 5))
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
                .frame(width: 79, alignment: .leading)
            HStack(spacing: 4) {
                Text("编码器").font(.system(size: 11)).foregroundStyle(muted)
                Text(count.map { String(format: "%+d", Int($0)) } ?? "—")
                    .font(.system(size: 12, weight: .medium, design: .monospaced))
                    .frame(width: 47, alignment: .trailing)
                    .foregroundStyle(count == nil ? muted : ink)
            }
            .fixedSize()
            .help("最近 40 ms 的轮子转动计数。手转也会产生读数，正负号表示方向。")
            Divider().overlay(separator).frame(height: 14)
            GeometryReader { proxy in
                let width = proxy.size.width
                let fraction = max(-1.0, min(1.0, Double(pwm ?? 0) / 1000))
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
            HStack(spacing: 4) {
                Text("目标 PWM")
                    .font(.system(size: 11, weight: .medium, design: .monospaced))
                    .foregroundStyle(muted)
                Text(pwm.map { String(format: "%+.1f%%", Double($0) / 10) } ?? "—")
                    .font(.system(size: 12, weight: .medium, design: .monospaced))
                    .frame(width: 53, alignment: .trailing)
                    .foregroundStyle(pwm == nil ? muted : ink)
            }
            .fixedSize()
            .help("控制器请求的占空比。该值无法确认驱动板实际输出或车轮转动。")
        }
        .accessibilityElement(children: .combine)
    }
}
