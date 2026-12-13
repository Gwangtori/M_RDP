import CMRDPCore
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

/// 주 디스플레이를 ScreenCaptureKit으로 캡처해서 서버 코어에 넣는다.
/// 해상도는 논리 해상도(포인트)로 받는다 (PLAN.md 6장 — Retina 2배 해상도는 보내지 않음).
final class ScreenCapturer: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private var stream: SCStream?
    private let queue = DispatchQueue(label: "mrdp.capture", qos: .userInteractive)
    private(set) var isRunning = false
    var showsCursor = false
    private var startedSize: (Int, Int)?
    private var watch: Timer?

    /// 클라이언트 창 크기가 바뀌면(모바일 회전 등) 새 크기로 다시 캡처한다.
    @MainActor func watchOutputSize() {
        watch?.invalidate()
        watch = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in
            guard let self, self.isRunning, let o = Self.outputSize(), let s = self.startedSize,
                  o.width != s.0 || o.height != s.1 else { return }
            self.startedSize = (o.width, o.height)
            Task { try? await self.restart() }
        }
    }

    @MainActor func stopWatching() {
        watch?.invalidate()
        watch = nil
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

    func start() async throws {
        guard !isRunning else { return }
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        guard let display = content.displays.first(where: { $0.displayID == CGMainDisplayID() })
            ?? content.displays.first else {
            throw NSError(domain: "M_RDP", code: 1, userInfo: [NSLocalizedDescriptionKey: "디스플레이를 찾지 못했습니다"])
        }
        let filter = SCContentFilter(display: display, excludingWindows: [])
        let cfg = SCStreamConfiguration()
        // 클라이언트 창에 꼭 맞는 크기로 받는다. 줄이든 키우든 ScreenCaptureKit이 Retina 원본에서
        // 고품질로 만들어 주므로, mstsc가 다시 늘리거나 줄여서 글자가 뭉개지는 일이 없다.
        let out = Self.outputSize() ?? (display.width, display.height)
        cfg.width = out.width
        cfg.height = out.height
        startedSize = (out.width, out.height)
        cfg.scalesToFit = true
        // 클라이언트 창과 같은 크기의 화면 가운데에 Mac 화면을 두고 나머지는 검게 채운다.
        if let r = Self.contentRect(), r.width < CGFloat(out.width) || r.height < CGFloat(out.height) {
            cfg.destinationRect = r
            cfg.backgroundColor = Self.black
        }
        cfg.pixelFormat = kCVPixelFormatType_32BGRA
        cfg.colorSpaceName = CGColorSpace.sRGB
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: 30)
        cfg.queueDepth = 5
        cfg.showsCursor = showsCursor
        cfg.capturesAudio = false

        let s = SCStream(filter: filter, configuration: cfg, delegate: self)
        try s.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
        try await s.startCapture()
        stream = s
        isRunning = true
    }

    func stop() async {
        guard let s = stream else { return }
        stream = nil
        isRunning = false
        try? await s.stopCapture()
    }

    func restart() async throws {
        await stop()
        try await start()
    }

    // MARK: SCStreamOutput

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, sampleBuffer.isValid else { return }
        // 화면이 바뀐 프레임(complete)만 보낸다. idle 프레임은 건너뛴다.
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false)
                as? [[SCStreamFrameInfo: Any]],
              let rawStatus = attachments.first?[.status] as? Int,
              SCFrameStatus(rawValue: rawStatus) == .complete,
              let pixelBuffer = sampleBuffer.imageBuffer else { return }

        CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddress(pixelBuffer) else { return }
        mrdp_push_frame(
            base.assumingMemoryBound(to: UInt8.self),
            UInt32(CVPixelBufferGetWidth(pixelBuffer)),
            UInt32(CVPixelBufferGetHeight(pixelBuffer)),
            UInt32(CVPixelBufferGetBytesPerRow(pixelBuffer))
        )
    }

    // MARK: SCStreamDelegate

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        NSLog("M_RDP: capture stopped: \(error.localizedDescription)")
        isRunning = false
        self.stream = nil
    }
}
