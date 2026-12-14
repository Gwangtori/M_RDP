import AppKit

@MainActor
enum AppMark {
    static let icon: NSImage = Bundle.main.url(forResource: "AppIcon", withExtension: "icns")
        .flatMap { NSImage(contentsOf: $0) } ?? NSApp.applicationIconImage

    // Preserve the cursor silhouette at menu-bar scale. Template rendering
    // lets macOS handle wallpaper contrast and the highlighted state.
    static func menu(connected: Bool) -> NSImage {
        let image = NSImage(size: NSSize(width: 20, height: 18), flipped: false) { _ in
            NSColor.black.set()
            let screen = NSBezierPath(roundedRect: NSRect(x: 1, y: 4.75, width: 17.5, height: 12),
                                      xRadius: 2, yRadius: 2)
            screen.lineWidth = 1.5
            if connected { screen.fill() } else { screen.stroke() }
            NSBezierPath(roundedRect: NSRect(x: 5, y: 1.5, width: 8, height: 1.5),
                         xRadius: 0.75, yRadius: 0.75).fill()
            let arrow = NSBezierPath()
            arrow.move(to: NSPoint(x: 9, y: 11))
            for (x,y) in [(19.5,7.0),(15.7,5.5),(19.0,2.2),(17.0,0.2),(13.7,3.5),(12.0,0.1)] {
                arrow.line(to: NSPoint(x: x, y: y))
            }
            arrow.close()
            arrow.lineJoinStyle = .round
            arrow.lineWidth = 2.4
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current?.compositingOperation = .clear
            arrow.stroke()
            NSGraphicsContext.restoreGraphicsState()
            arrow.fill()
            return true
        }
        image.isTemplate = true
        image.accessibilityDescription = connected ? "M_RDP 연결됨" : "M_RDP 연결 대기"
        return image
    }
}
