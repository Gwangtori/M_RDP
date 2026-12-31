import CMRDPCore
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

/// 주 디스플레이를 ScreenCaptureKit으로 캡처해서 서버 코어에 넣는다.
/// 작은 창에서는 2배로 받아 콘텐츠만 고품질 축소한 뒤 여백을 넣는다.
final class ScreenCapturer: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private var stream: SCStream?
    private let queue = DispatchQueue(label: "mrdp.capture", qos: .userInteractive)
    private var revision = 0
    private var transitioning = false
    private var retryAfter = 0.0
    var showsCursor = false
    private var startedSize: (Int, Int)?
    private weak var outputStream: SCStream?
    private var resampler: DesktopResampler?
    private var frames = 0
    private var watch: Timer?
    private var arrival = CaptureWatch()
    /// 캡처를 다시 시작해도 화면이 오지 않을 때. 가상 화면을 새로 만들었으면 true.
    var onStalled: ((_ rebuild: Bool) -> Bool)?

    // Serialize start/stop on the main actor. A late callback from a previous
    // session must never clear the replacement stream or restart after logout.
    @MainActor func watchOutputSize() {
        watch?.invalidate()
        arrival.reset()
        let timer = Timer(timeInterval: 0.5, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.checkCapture() }
        }
        watch = timer
        RunLoop.main.add(timer, forMode: .common)
        restart()
    }

    @MainActor private func checkCapture() {
        guard watch != nil, !transitioning else { return }
        if stream == nil {
            if ProcessInfo.processInfo.systemUptime >= retryAfter { restart() }
        } else if let o = Self.outputSize(), let s = startedSize, o.width != s.0 || o.height != s.1 {
            restart()
        } else if arrival.waiting {
            checkArrival()
        }
    }

    /// 캡처가 시작됐다고 해도 화면이 오지 않을 수 있다. 첫 화면이 올 때까지 지켜본다.
    @MainActor private func checkArrival() {
        if queue.sync(execute: { frames > 0 }) {
            let attempts = arrival.arrived()
            if attempts > 0 { ServerController.log("화면이 다시 옴 (다시 시도 \(attempts)번)") }
            return
        }
        guard let step = arrival.overdue(at: ProcessInfo.processInfo.systemUptime) else { return }
        let rebuilt = onStalled?(step == .rebuild) ?? false
        if arrival.shouldLog {
            ServerController.log("캡처를 시작했는데 화면이 오지 않음: \(rebuilt ? "가상 화면과 " : "")캡처 다시 시작 (\(arrival.attempts)번째)")
        }
        restart()
    }

    /// 화면이 다 깨어남. 깨어나는 도중에 시작한 캡처에는 화면이 오지 않을 수 있어 새로 시작한다.
    @MainActor func displayWoke() {
        guard watch != nil, arrival.waiting || transitioning, !queue.sync(execute: { frames > 0 }) else { return }
        ServerController.log("화면이 깨어나 캡처 다시 시작")
        restart()
    }

    @MainActor func stopWatching() {
        watch?.invalidate()
        watch = nil
        restart()
    }

    @MainActor func restart() {
        revision &+= 1
        guard !transitioning else { return }
        transitioning = true
        Task { @MainActor in
            defer { transitioning = false }
            while true {
                let ticket = revision
                await stop()
                guard watch != nil else { return }
                if ticket != revision { continue }
                do {
                    try await start(ticket)
                } catch {
                    if ticket == revision {
                        retryAfter = ProcessInfo.processInfo.systemUptime + 3
                        ServerController.log("화면 캡처 시작 실패: \(error.localizedDescription)")
                    }
                }
                if ticket == revision { return }
            }
        }
    }

    /// 주 디스플레이의 논리 크기 (포인트)
    static func mainDisplaySize() -> (width: Int, height: Int) {
        let b = CGDisplayBounds(CGMainDisplayID())
        return (Int(b.width), Int(b.height))
    }

    /// 주 디스플레이의 배율 (Retina = 2)
    static func mainDisplayScale() -> Double {
        guard let mode = CGDisplayCopyDisplayMode(CGMainDisplayID()), mode.width > 0 else { return 1 }
        return Double(mode.pixelWidth) / Double(mode.width)
    }

    /// 보낼 화면 크기: 코어가 클라이언트 창에 맞춰 정한 크기. 모르면 포인트 크기.
    static func outputSize() -> (width: Int, height: Int)? {
        var w: UInt32 = 0, h: UInt32 = 0
        mrdp_output_size(&w, &h)
        return w > 0 && h > 0 ? (Int(w), Int(h)) : nil
    }

    /// SCStreamConfiguration.backgroundColor는 색을 붙잡아 두지 않는다(assign). 임시 색을 넣으면
    /// 이미 해제된 색을 읽다가 앱이 죽는다 (0.2.15). 앱이 사는 동안 남는 색을 쓴다.
    private static let black = CGColor(gray: 0, alpha: 1)

    /// 보낼 화면 안에서 Mac 화면이 놓일 자리
    static func contentRect() -> CGRect? {
        var x: UInt32 = 0, y: UInt32 = 0, w: UInt32 = 0, h: UInt32 = 0
        mrdp_content_rect(&x, &y, &w, &h)
        return w > 0 && h > 0 ? CGRect(x: Int(x), y: Int(y), width: Int(w), height: Int(h)) : nil
    }

    /// 보내는 Mac 화면 / 포인트 비율 (커서 크기 맞추기용)
    static var outputScale: Double {
        guard let r = contentRect() else { return 1 }
        return Double(r.width) / Double(max(1, mainDisplaySize().width))
    }

    @MainActor private func start(_ ticket: Int) async throws {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        guard ticket == revision else { return }
        guard let display = content.displays.first(where: { $0.displayID == CGMainDisplayID() })
            ?? content.displays.first else {
            throw NSError(domain: "M_RDP", code: 1, userInfo: [NSLocalizedDescriptionKey: "디스플레이를 찾지 못했습니다"])
        }
        let filter = SCContentFilter(display: display, excludingWindows: [])
        let cfg = SCStreamConfiguration()
        let out = Self.outputSize() ?? (display.width, display.height)
        startedSize = (out.width, out.height)
        cfg.scalesToFit = true
        let rect = Self.contentRect() ?? CGRect(x: 0, y: 0, width: out.width, height: out.height)
        let source: (Int, Int)? = CGDisplayCopyDisplayMode(display.displayID).flatMap { mode in
            guard mode.pixelWidth > mode.width else { return nil }
            return DesktopResampler.sourceSize(pixelWidth: mode.pixelWidth, pixelHeight: mode.pixelHeight, rect: rect)
        }
        let scaler = source == nil ? nil : DesktopResampler(width: out.width, height: out.height, rect: rect)
        if let (width, height) = source, scaler != nil {
            cfg.width = width
            cfg.height = height
            cfg.preservesAspectRatio = false
            ServerController.log("Retina 축소: \(cfg.width)×\(cfg.height) → \(Int(rect.width))×\(Int(rect.height))")
        } else {
            cfg.width = out.width
            cfg.height = out.height
            if rect.width < CGFloat(out.width) || rect.height < CGFloat(out.height) {
                cfg.destinationRect = rect
                cfg.backgroundColor = Self.black
            }
        }
        cfg.pixelFormat = kCVPixelFormatType_32BGRA
        cfg.colorSpaceName = CGColorSpace.sRGB
        // The core retains only the newest complete frame. Keep the capture
        // queue short so a slow writer does not replay an old transition.
        // 120Hz 화면에서 1/60초를 달라고 하면 조금만 어긋나도 한 번을 건너뛰어 열 장에 한 장쯤 빠진다 (초당 57장).
        // 조금 짧게 두면 두 번에 한 번씩 고르게 온다 (61장). 더 짧으면 120장이 와서 일만 늘어난다.
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: 70)
        cfg.queueDepth = 3
        cfg.showsCursor = showsCursor
        cfg.capturesAudio = false

        let s = SCStream(filter: filter, configuration: cfg, delegate: self)
        try s.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
        queue.sync {
            outputStream = s
            resampler = scaler
            frames = 0
        }
        stream = s
        do {
            try await s.startCapture()
        } catch {
            if stream === s { detach(s) }
            throw error
        }
        guard ticket == revision, stream === s else { return }
        retryAfter = 0
        arrival.began(at: ProcessInfo.processInfo.systemUptime)
        ServerController.log("화면 캡처 시작: \(out.width)x\(out.height), 자리 \(rect)")
    }

    @MainActor private func detach(_ s: SCStream) {
        stream = nil
        arrival.ended()
        queue.sync {
            if outputStream === s { outputStream = nil; resampler = nil; frames = 0 }
        }
    }

    @MainActor private func stop() async {
        guard let s = stream else { return }
        detach(s)
        try? await s.stopCapture()
    }

    // MARK: SCStreamOutput

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard stream === outputStream, type == .screen, sampleBuffer.isValid else { return }
        // 화면이 바뀐 프레임(complete)만 보낸다. idle 프레임은 건너뛴다.
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false)
                as? [[SCStreamFrameInfo: Any]],
              let rawStatus = attachments.first?[.status] as? Int,
              SCFrameStatus(rawValue: rawStatus) == .complete,
              let pixelBuffer = sampleBuffer.imageBuffer else { return }

        // GPU로 줄이면 CPU가 원본을 읽지 않으므로 잠그지도, 결과를 복사하지도 않는다.
        if let scaler = resampler, let output = scaler.render(pixelBuffer) {
            count(output.pixels, scaler.width, scaler.height, scaler.width * 4)
            mrdp_push_shared_frame(output.pixels.assumingMemoryBound(to: UInt8.self),
                                   UInt32(scaler.width), UInt32(scaler.height), UInt32(scaler.width * 4),
                                   Unmanaged.passRetained(output).toOpaque(), { owner in
                if let owner { Unmanaged<SharedFrame>.fromOpaque(owner).release() }
            }, output.changed, output.changed?.count ?? 0)
            return
        }
        CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddress(pixelBuffer) else { return }
        var w = CVPixelBufferGetWidth(pixelBuffer), h = CVPixelBufferGetHeight(pixelBuffer)
        var bpr = CVPixelBufferGetBytesPerRow(pixelBuffer)
        var pixels = base
        if let scaler = resampler {
            guard let output = scaler.render(base, sourceWidth: w, sourceHeight: h, stride: bpr) else { return }
            pixels = output
            w = scaler.width
            h = scaler.height
            bpr = w * 4
        }
        count(pixels, w, h, bpr)
        mrdp_push_frame(pixels.assumingMemoryBound(to: UInt8.self), UInt32(w), UInt32(h), UInt32(bpr))
    }

    /// 화면이 검게 캡처되는지 나중에 알 수 있게 몇 장만 골라 기록한다.
    private func count(_ pixels: UnsafeMutableRawPointer, _ w: Int, _ h: Int, _ bpr: Int) {
        frames += 1
        if frames == 1 || frames == 300 {
            let p = pixels.assumingMemoryBound(to: UInt8.self)
            var lit = 0, total = 0
            for y in stride(from: 0, to: h, by: 23) {
                for x in stride(from: 0, to: w, by: 29) {
                    let o = y * bpr + x * 4
                    total += 1
                    if p[o] > 12 || p[o + 1] > 12 || p[o + 2] > 12 { lit += 1 }
                }
            }
            ServerController.log("화면 프레임 \(frames)번째: \(w)x\(h), 밝은 점 \(lit * 100 / max(1, total))%")
        }
    }

    // MARK: SCStreamDelegate

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        Task { @MainActor [weak self] in
            guard let self, self.stream === stream else { return }
            self.detach(stream)
            self.retryAfter = ProcessInfo.processInfo.systemUptime + 1
            ServerController.log("화면 캡처 멈춤: \(error.localizedDescription)")
        }
    }
}
