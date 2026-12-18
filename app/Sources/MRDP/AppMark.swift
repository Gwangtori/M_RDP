import AppKit

@MainActor
enum AppMark {
    static let icon: NSImage = Bundle.main.url(forResource: "AppIcon", withExtension: "icns")
        .flatMap { NSImage(contentsOf: $0) } ?? NSApp.applicationIconImage

    // The rear window fills when connected. Keep the arrow transparent so
    // the template remains legible on both light and dark menu bars.
    static func menu(connected: Bool) -> NSImage {
        let image = NSImage(size: NSSize(width: 20, height: 18), flipped: false) { _ in
            NSColor.black.set()
            let rear = NSBezierPath(roundedRect: NSRect(x: 1.25, y: 1.75, width: 13, height: 9),
                                    xRadius: 2, yRadius: 2)
            rear.lineWidth = 1.5
            if connected { rear.fill() } else { rear.stroke() }

            let front = NSBezierPath(roundedRect: NSRect(x: 6, y: 7, width: 14, height: 10.5),
                                     xRadius: 2.5, yRadius: 2.5)
            front.lineWidth = 2.5
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current?.compositingOperation = .clear
            front.stroke()
            NSGraphicsContext.restoreGraphicsState()
            front.fill()

            let arrow = NSBezierPath()
            arrow.move(to: NSPoint(x: 10.5, y: 9.75))
            arrow.line(to: NSPoint(x: 15.5, y: 14.75))
            arrow.move(to: NSPoint(x: 11.25, y: 14.75))
            arrow.line(to: NSPoint(x: 15.5, y: 14.75))
            arrow.line(to: NSPoint(x: 15.5, y: 10.5))
            arrow.lineCapStyle = .round
            arrow.lineJoinStyle = .round
            arrow.lineWidth = 1.6
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current?.compositingOperation = .clear
            arrow.stroke()
            NSGraphicsContext.restoreGraphicsState()
            return true
        }
        image.isTemplate = true
        image.accessibilityDescription = connected ? "M_RDP 연결됨" : "M_RDP 연결 대기"
        return image
    }
}
