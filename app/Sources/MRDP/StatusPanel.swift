import AppKit
import ServiceManagement
import SwiftUI

// MARK: - 모델

/// 메뉴바 패널에 보이는 상태와 동작.
@MainActor
final class StatusModel: ObservableObject {
    @Published var state: ServerController.State = .stopped
    @Published var port: UInt16 = 3389
    @Published var host: String?
    @Published var ips: [String] = []
    @Published var username = ""
    @Published var screenOK = true
    @Published var axOK = true
    @Published var accountOK = true
    @Published var isKorean = false
    @Published var fingerprint: String?

    @Published var rightAltIsHangul = ServerController.rightAltIsHangul
    @Published var sendCursorShape = ServerController.sendCursorShape
    @Published var clipboardSync = ServerController.clipboardSync
    @Published var fillHeight = ServerController.fillHeight
    @Published var sendVideo = ServerController.sendVideo
    @Published var matchResolution = ServerController.matchResolution
    @Published var preventSleep = ServerController.preventSleep
    @Published var lidSleepDisabled = false
    @Published var keepDisplayOn = ServerController.keepDisplayOn
    @Published var allowExternal = ServerController.allowExternal
    @Published var launchAtLogin = false
    @Published var loginNeedsApproval = false
    @Published var update: Updater.Status = .idle
    var updateEnabled = Updater.isConfigured

    // AppDelegate가 채운다
    var onRightAlt: (Bool) -> Void = { _ in }
    var onCursorShape: (Bool) -> Void = { _ in }
    var onLaunchAtLogin: (Bool) -> Void = { _ in }
    var onSetup: () -> Void = {}
    var onEditAccount: () -> Void = {}
    var onToggleInput: () -> Void = {}
    var onOpenLog: () -> Void = {}
    var onRefreshScreen: () -> Void = {}
    var onRestart: () -> Void = {}
    var onQuit: () -> Void = {}
    var onClipboard: (Bool) -> Void = { _ in }
    var onFillHeight: (Bool) -> Void = { _ in }
    var onSendVideo: (Bool) -> Void = { _ in }
    var onMatchResolution: (Bool) -> Void = { _ in }
    var onPreventSleep: (Bool) -> Void = { _ in }
    var onLidSleep: (Bool) -> Void = { _ in }
    var onKeepDisplayOn: (Bool) -> Void = { _ in }
    var onAllowExternal: (Bool) -> Void = { _ in }
    var onCheckUpdate: () -> Void = {}
    var onInstallUpdate: () -> Void = {}

    /// 업데이트 배너를 보여 줄지
    var showsUpdateBanner: Bool {
        switch update {
        case .available, .downloading, .installing: return true
        default: return false
        }
    }

    var updateMenuTitle: String {
        switch update {
        case .idle: return "업데이트 확인"
        case .checking: return "업데이트 확인 중…"
        case .upToDate: return "업데이트 확인 (최신 버전입니다)"
        case .available(let v): return "\(v) 버전으로 업데이트"
        case .downloading: return "업데이트 내려받는 중…"
        case .installing: return "업데이트 설치 중…"
        case .failed(let e): return "업데이트 확인 (실패: \(e))"
        }
    }

    var needsSetup: Bool { !accountOK || !screenOK || !axOK }

    var setupMessage: String {
        var missing: [String] = []
        if !screenOK { missing.append("화면 기록") }
        if !axOK { missing.append("손쉬운 사용") }
        if !missing.isEmpty { return "\(missing.joined(separator: "·")) 권한이 필요합니다." }
        return "접속 계정을 만들어야 합니다."
    }

    var stateText: String {
        switch state {
        case .stopped: return "서버 꺼짐"
        case .needsAccount: return "접속 계정 필요"
        case .listening: return "접속 대기 중"
        case .connected: return "원격 접속 중"
        case .error(let msg): return msg
        }
    }

    var stateColor: Color {
        switch state {
        case .listening: return .green
        case .connected: return .blue
        case .stopped: return .gray
        case .needsAccount, .error: return .orange
        }
    }

    func binding(_ key: ReferenceWritableKeyPath<StatusModel, Bool>, _ apply: @escaping (Bool) -> Void) -> Binding<Bool> {
        Binding(get: { self[keyPath: key] }, set: { self[keyPath: key] = $0; apply($0) })
    }
}

// MARK: - 패널 창

/// 메뉴바 아이콘 아래에 뜨는 반투명 패널. 바깥을 누르거나 Esc를 누르면 닫힌다.
@MainActor
final class StatusPanelController: NSObject, NSWindowDelegate {
    let model: StatusModel
    private let panel: KeyPanel
    private let host: NSHostingView<StatusPanelView>
    private var clickMonitor: Any?
    private var keyMonitor: Any?

    var isShown: Bool { panel.isVisible }

    init(model: StatusModel) {
        self.model = model
        host = NSHostingView(rootView: StatusPanelView(model: model))
        panel = KeyPanel(contentRect: NSRect(x: 0, y: 0, width: 340, height: 400),
                         styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        super.init()
        panel.isFloatingPanel = true
        panel.level = .statusBar
        panel.backgroundColor = .clear
        panel.isOpaque = false
        panel.hasShadow = true
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        panel.delegate = self

        let blur = NSVisualEffectView()
        blur.material = .popover
        blur.state = .active
        blur.blendingMode = .behindWindow
        // behindWindow 블러는 layer의 cornerRadius로 잘리지 않아 모서리 밖에 흰 사각형이 남는다.
        // maskImage로 둥근 모양을 직접 지정하면 블러와 창 그림자가 모두 둥글게 잘린다.
        blur.maskImage = Self.roundedMask(radius: 14)
        blur.wantsLayer = true
        blur.layer?.cornerRadius = 14
        blur.layer?.cornerCurve = .continuous
        blur.layer?.borderWidth = 0.5
        blur.layer?.borderColor = NSColor.white.withAlphaComponent(0.12).cgColor
        host.translatesAutoresizingMaskIntoConstraints = false
        blur.addSubview(host)
        NSLayoutConstraint.activate([
            host.leadingAnchor.constraint(equalTo: blur.leadingAnchor),
            host.trailingAnchor.constraint(equalTo: blur.trailingAnchor),
            host.topAnchor.constraint(equalTo: blur.topAnchor),
            host.bottomAnchor.constraint(equalTo: blur.bottomAnchor),
        ])
        panel.contentView = blur
    }

    /// 늘어나는 둥근 사각형 마스크 (가운데만 늘어나고 모서리는 그대로)
    private static func roundedMask(radius r: CGFloat) -> NSImage {
        let side = r * 2 + 1
        let img = NSImage(size: NSSize(width: side, height: side), flipped: false) { rect in
            NSColor.black.setFill()
            NSBezierPath(roundedRect: rect, xRadius: r, yRadius: r).fill()
            return true
        }
        img.capInsets = NSEdgeInsets(top: r, left: r, bottom: r, right: r)
        img.resizingMode = .stretch
        return img
    }

    func toggle(below button: NSStatusBarButton?) {
        isShown ? close() : show(below: button)
    }

    func show(below button: NSStatusBarButton?) {
        fitSize()
        if let button, let bw = button.window {
            let r = bw.convertToScreen(button.convert(button.bounds, to: nil))
            let screen = bw.screen?.visibleFrame ?? NSScreen.main?.visibleFrame ?? .zero
            var x = r.midX - panel.frame.width / 2
            x = min(max(x, screen.minX + 8), screen.maxX - panel.frame.width - 8)
            panel.setFrameTopLeftPoint(NSPoint(x: x, y: r.minY - 6))
        }
        panel.alphaValue = 0
        panel.makeKeyAndOrderFront(nil)
        NSAnimationContext.runAnimationGroup { $0.duration = 0.12; panel.animator().alphaValue = 1 }

        clickMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) { [weak self] _ in
            MainActor.assumeIsolated { self?.close() }
        }
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] e in
            if e.keyCode == 53 { MainActor.assumeIsolated { self?.close() }; return nil } // Esc
            return e
        }
    }

    func close() {
        guard panel.isVisible else { return }
        if let m = clickMonitor { NSEvent.removeMonitor(m) }
        if let m = keyMonitor { NSEvent.removeMonitor(m) }
        clickMonitor = nil
        keyMonitor = nil
        panel.orderOut(nil)
    }

    /// 내용(권한 경고 표시 여부 등)에 맞춰 높이를 맞춘다. 위쪽 모서리를 고정한다.
    func fitSize() {
        host.layoutSubtreeIfNeeded()
        let size = host.fittingSize
        let top = panel.frame.maxY
        var f = panel.frame
        f.size = NSSize(width: 340, height: size.height)
        f.origin.y = top - size.height
        panel.setFrame(f, display: true)
        panel.invalidateShadow() // 그림자를 둥근 모양 기준으로 다시 계산
    }

    func windowDidResignKey(_ notification: Notification) { close() }

    /// 디자인 확인용 PNG
    func snapshot(to url: URL) {
        panel.setFrameOrigin(NSPoint(x: 200, y: 200))
        panel.orderFront(nil)
        fitSize()
        guard let view = panel.contentView,
              let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return }
        view.cacheDisplay(in: view.bounds, to: rep)
        try? rep.representation(using: .png, properties: [:])?.write(to: url)
        panel.orderOut(nil)
    }
}

private final class KeyPanel: NSPanel {
    override var canBecomeKey: Bool { true }
}

// MARK: - 화면

struct StatusPanelView: View {
    @ObservedObject var model: StatusModel

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            header

            if model.needsSetup { setupBanner }
            if model.showsUpdateBanner { updateBanner }

            section("접속 정보") {
                if let host = model.host {
                    CopyRow(label: "주소", value: host, labelWidth: 46, fontSize: 12, monospaced: false)
                    rowDivider
                }
                ForEach(model.ips, id: \.self) { ip in
                    CopyRow(label: "IP", value: ip, labelWidth: 46, fontSize: 12, monospaced: false)
                    rowDivider
                }
                CopyRow(label: "사용자", value: model.username, labelWidth: 46, fontSize: 12, monospaced: false)
            }

            section("옵션") {
                ToggleRow(icon: "globe", tint: .blue, title: "오른쪽 Alt로 한/영 전환",
                          isOn: model.binding(\.rightAltIsHangul, model.onRightAlt))
                rowDivider
                ToggleRow(icon: "cursorarrow", tint: .purple, title: "커서 모양 보내기",
                          detail: "끄면 커서를 화면에 그려서 보냅니다",
                          isOn: model.binding(\.sendCursorShape, model.onCursorShape))
                rowDivider
                ToggleRow(icon: "rectangle.dashed", tint: .green, title: "Mac 해상도를 접속 창에 맞추기",
                          detail: "끄면 Mac 해상도는 그대로 두고 화면을 창에 맞춤",
                          isOn: model.binding(\.matchResolution, model.onMatchResolution))
                rowDivider
                ToggleRow(icon: "doc.on.clipboard", tint: .teal, title: "클립보드 공유",
                          detail: "Mac ↔ Windows 텍스트와 그림 공유",
                          isOn: model.binding(\.clipboardSync, model.onClipboard))
                rowDivider
                ToggleRow(icon: "moon.zzz", tint: .indigo, title: "잠자기 막기",
                          detail: "켜져 있는 동안 Mac이 저절로 잠들지 않습니다",
                          isOn: model.binding(\.preventSleep, model.onPreventSleep))
                rowDivider
                ToggleRow(icon: "laptopcomputer", tint: .purple, title: "덮어도 잠자기 안 함",
                          detail: model.lidSleepDisabled
                            ? "덮어도 켜져 있음. 앱을 끄면 풀립니다"
                            : "처음 한 번 Mac 암호를 묻습니다",
                          isOn: Binding(get: { model.lidSleepDisabled }, set: { model.onLidSleep($0) }))
                rowDivider
                ToggleRow(icon: "sun.max", tint: .orange, title: "화면 항상 켜 두기",
                          detail: "끄면 접속 중일 때만 화면이 꺼지지 않습니다",
                          isOn: model.binding(\.keepDisplayOn, model.onKeepDisplayOn))
                rowDivider
                ToggleRow(icon: "globe", tint: .red, title: "외부 접속 허용",
                          detail: model.allowExternal
                            ? "인터넷 어디서나 접속 시도 가능. 비밀번호를 길게 쓰세요"
                            : "끄면 같은 공유기(사설망)에서만 접속됩니다",
                          isOn: model.binding(\.allowExternal, model.onAllowExternal))
                rowDivider
                ToggleRow(icon: "power", tint: .gray, title: "로그인 시 자동 실행",
                          detail: model.loginNeedsApproval ? "시스템 설정 > 로그인 항목에서 M_RDP를 허용하세요" : nil,
                          isOn: model.binding(\.launchAtLogin, model.onLaunchAtLogin))
            }

            footer
        }
        .padding(14)
        .frame(width: 340)
        .fixedSize(horizontal: false, vertical: true)
    }

    // 앱 아이콘 + 이름 + 상태
    private var header: some View {
        HStack(spacing: 10) {
            Image(nsImage: AppMark.icon)
                .resizable()
                .frame(width: 36, height: 36)
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text("M_RDP").font(.system(size: 14, weight: .semibold))
                    Text(verbatim: "v\(AppVersion.short)")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(.secondary)
                        .help("빌드: \(AppVersion.buildDescription)")
                }
                HStack(spacing: 5) {
                    Circle().fill(model.stateColor).frame(width: 7, height: 7)
                    Text(model.stateText).font(.system(size: 12)).foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
            Spacer()
            if model.state == .listening || model.state == .connected {
                Text(verbatim: "포트 \(model.port)")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(Capsule().fill(Color.primary.opacity(0.07)))
            }
        }
    }

    private var setupBanner: some View {
        HStack(spacing: 10) {
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 15))
                .foregroundStyle(.orange)
            VStack(alignment: .leading, spacing: 1) {
                Text("설정이 끝나지 않았습니다").font(.system(size: 12, weight: .semibold))
                Text(model.setupMessage).font(.system(size: 11)).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 6)
            Button("설정") { model.onSetup() }
                .controlSize(.small)
                .buttonStyle(.borderedProminent)
                .tint(.orange)
        }
        .padding(10)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.orange.opacity(0.12)))
    }

    private var updateBanner: some View {
        let (title, detail, busy): (String, String, Bool) = {
            switch model.update {
            case .available(let v): return ("새 버전 \(v)", "지금 \(AppVersion.short) 사용 중", false)
            case .downloading(let v): return ("\(v) 내려받는 중…", "잠시만 기다리세요", true)
            case .installing(let v): return ("\(v) 설치 중…", "끝나면 자동으로 다시 켜집니다", true)
            default: return ("", "", false)
            }
        }()
        return HStack(spacing: 10) {
            Image(systemName: "arrow.down.circle.fill")
                .font(.system(size: 15))
                .foregroundStyle(.blue)
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(.system(size: 12, weight: .semibold))
                Text(detail).font(.system(size: 11)).foregroundStyle(.secondary)
            }
            Spacer(minLength: 6)
            if busy {
                ProgressView().controlSize(.small)
            } else {
                Button { model.onInstallUpdate() } label: {
                    Text("지금 업데이트").font(.system(size: 12, weight: .semibold)).padding(.horizontal, 4)
                }
                .controlSize(.regular)
                .buttonStyle(.borderedProminent)
                .tint(.blue)
            }
        }
        .padding(10)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.blue.opacity(0.10)))
    }

    private var footer: some View {
        HStack(spacing: 4) {
            Button { model.onEditAccount() } label: {
                Label("계정 변경", systemImage: "person.badge.key")
            }
            .buttonStyle(PanelButtonStyle())

            Spacer()

            Menu {
                Button("버전 \(AppVersion.short) · \(AppVersion.buildDescription) 빌드 (복사)") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(AppVersion.full, forType: .string)
                }
                if model.updateEnabled {
                    Button(model.updateMenuTitle) {
                        if case .available = model.update { model.onInstallUpdate() } else { model.onCheckUpdate() }
                    }
                    .disabled({
                        switch model.update {
                        case .checking, .downloading, .installing: return true
                        default: return false
                        }
                    }())
                }
                Divider()
                Button("한/영 전환 테스트 (현재: \(model.isKorean ? "한글" : "영문"))") { model.onToggleInput() }
                Divider()
                if let fp = model.fingerprint {
                    Button("인증서 지문 복사") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(fp, forType: .string)
                    }
                }
                Toggle("높이에 맞춰 확대 · 가장자리에서 좌우 이동",
                       isOn: model.binding(\.fillHeight, model.onFillHeight))
                Toggle("움직이는 화면을 영상(H.264)으로 전송 · 다음 접속부터",
                       isOn: model.binding(\.sendVideo, model.onSendVideo))
                Button("로그 보기") { model.onOpenLog() }
                if model.state == .connected {
                    Button("원격 화면 새로 고침") { model.onRefreshScreen() }
                }
                Button("서버 다시 시작") { model.onRestart() }
            } label: {
                Image(systemName: "ellipsis.circle").font(.system(size: 14))
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()
            .help("더 보기")
            .padding(.horizontal, 6)

            Button { model.onQuit() } label: {
                Image(systemName: "power").font(.system(size: 13, weight: .medium))
            }
            .buttonStyle(PanelButtonStyle())
            .help("M_RDP 종료")
        }
    }

    private var rowDivider: some View {
        Divider().padding(.leading, 12)
    }

    private func section<C: View>(_ title: String, @ViewBuilder content: () -> C) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(.secondary)
                .padding(.leading, 4)
            VStack(spacing: 0) { content() }
                .background(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(Color.primary.opacity(0.05))
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(Color.primary.opacity(0.06))
                )
        }
    }
}

private struct ToggleRow: View {
    let icon: String
    let tint: Color
    let title: String
    var detail: String? = nil
    @Binding var isOn: Bool

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: icon)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(.white)
                .frame(width: 22, height: 22)
                .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(tint.gradient))
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(.system(size: 12))
                if let detail {
                    Text(detail).font(.system(size: 10.5)).foregroundStyle(.secondary)
                }
            }
            Spacer(minLength: 8)
            Toggle("", isOn: $isOn)
                .toggleStyle(.switch)
                .controlSize(.mini)
                .labelsHidden()
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
    }
}

/// 마우스를 올리면 살짝 배경이 생기는 버튼 (메뉴 항목 느낌)
private struct PanelButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        HoverBox(pressed: configuration.isPressed) {
            configuration.label
                .font(.system(size: 12))
                .labelStyle(.titleAndIcon)
        }
    }
}

@MainActor
private final class HoverFlag: ObservableObject {
    @Published var on = false
}

private struct HoverBox<C: View>: View {
    let pressed: Bool
    @ViewBuilder var content: C
    @StateObject private var hover = HoverFlag()

    var body: some View {
        content
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .fill(Color.primary.opacity(pressed ? 0.14 : (hover.on ? 0.08 : 0)))
            )
            .contentShape(Rectangle())
            .onHover { hover.on = $0 }
    }
}

/// Info.plist의 버전 정보. 빌드 번호(CFBundleVersion)는 빌드 시각 "yyyyMMdd.HHmm"이다.
enum AppVersion {
    static var short: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "개발용"
    }

    static var build: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "-"
    }

    /// 예: "12월 14일 15:30"
    static var buildDescription: String {
        let parts = build.split(separator: ".")
        guard parts.count == 2, parts[0].count == 8, parts[1].count == 4,
              let month = Int(parts[0].dropFirst(4).prefix(2)), let day = Int(parts[0].suffix(2)) else { return build }
        return "\(month)월 \(day)일 \(parts[1].prefix(2)):\(parts[1].suffix(2))"
    }

    static var full: String { "M_RDP \(short) (\(build))" }
}
