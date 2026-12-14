// Manual local VM test target. Receives only this window's own AppKit events.
// Count M_RDP events only. Never print typed characters or pasteboard data.
import AppKit

// Log only whether the test editor actually inserted a paste. Never record
// clipboard contents or keystrokes, even if focus is changed during a test.
final class TestEditor: NSTextView {
    override func paste(_ sender: Any?) {
        let before = string
        super.paste(sender)
        print("editor paste changed", before != string)
        fflush(stdout)
    }
}

final class Target: NSView {
    let summary = NSTextField(labelWithString: "M_RDP input test")
    var untagged = 0, edits = 0, arrows = 0, special = 0
    var rightDowns = 0, rightUps = 0
    var clicks = 0, ups = 0, drags = 0, wheels = 0, keys = 0, undoCount = 0
    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func hitTest(_ point: NSPoint) -> NSView? { bounds.contains(point) ? self : nil }
    func remote(_ event: NSEvent) -> Bool {
        event.cgEvent?.getIntegerValueField(.eventSourceUserData) == 0x4D524450
    }
    let feedback = NSView(frame: NSRect(x: 675, y: 175, width: 100, height: 70))
    private var shown = false
    func mark(_ event: NSEvent) {
        guard !feedback.isHidden else { return }
        shown.toggle()
        feedback.layer?.backgroundColor = (shown ? NSColor.green : NSColor.red).cgColor
        // Includes only Mac injection to AppKit delivery, not the RDP round trip.
        let delay = ProcessInfo.processInfo.systemUptime - event.timestamp
        if delay >= 0 { print("AppKit dispatch us", Int(delay * 1_000_000)) }
    }
    func update() {
        summary.stringValue = "edit \(edits)  clicks \(clicks)/\(ups)    drag \(drags)    wheel \(wheels)    key \(keys)    undo \(undoCount)"
        print(summary.stringValue, "right", rightDowns, rightUps, "edits", edits, "arrows", arrows, "special", special)
        fflush(stdout)
    }
    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        if remote(event) {
            // Timestamp delivery before activation can block on the window server.
            mark(event)
            NSApp.activate(ignoringOtherApps: true)
            window?.makeKeyAndOrderFront(nil)
            clicks += 1
            update()
        }
        else { untagged += 1; print("untagged clicks", untagged); fflush(stdout) }
    }
    override func mouseUp(with event: NSEvent) { if remote(event) { ups += 1; update() } }
    override func rightMouseDown(with event: NSEvent) {
        if remote(event) { rightDowns += 1; update() }
    }
    override func rightMouseUp(with event: NSEvent) {
        if remote(event) { rightUps += 1; update() }
    }
    override func mouseDragged(with event: NSEvent) {
        if remote(event) { drags += 1 }
    }
    override func scrollWheel(with event: NSEvent) { if remote(event) { wheels += 1; update() } }
    let status = NSTextField(labelWithString: "F6 Copy text    F7 Copy test image    F8 Check paste")
    // Explicit fixture commands only. Do not log clipboard contents.
    func sample(_ code: UInt16) {
        let pb = NSPasteboard.general
        let marker = "M_RDP 한글 38"
        switch code {
        case 97:
            pb.clearContents()
            status.stringValue = pb.setString(marker, forType: .string) ? "Mac copied test text" : "Copy failed"
        case 98:
            let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 320, pixelsHigh: 180,
                bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                colorSpaceName: .deviceRGB, bytesPerRow: 1280, bitsPerPixel: 32)!
            for y in 0..<180 {
                for x in 0..<320 {
                    let p = rep.bitmapData! + y * rep.bytesPerRow + 4 * x
                    p[0] = x >= 160 || y < 90 ? 255 : 0
                    p[1] = x >= 160 ? 255 : 0
                    p[2] = x < 160 && y >= 90 ? 255 : 0
                    p[3] = 255
                }
            }
            pb.clearContents()
            status.stringValue = pb.setData(rep.representation(using: .png, properties: [:])!, forType: .png) ? "Mac copied 320x180 RGB" : "Copy failed"
        case 101: // F9: capture just this test view, including its current counters.
            guard let rep = bitmapImageRepForCachingDisplay(in: bounds) else { return }
            cacheDisplay(in: bounds, to: rep)
            guard let data = rep.tiffRepresentation else { return }
            pb.clearContents()
            status.stringValue = pb.setData(data, forType: .tiff) ? "View copied \(rep.pixelsWide)x\(rep.pixelsHigh)" : "Copy failed"
        case 100:
            if let text = pb.string(forType: .string), text == marker || text == marker + "77" || text == "mr38test" {
                status.stringValue = text == marker ? "Original text" : "Windows text matched"
            } else if let data = pb.data(forType: .png) ?? pb.data(forType: .tiff),
                      let r = NSBitmapImageRep(data: data) {
                let matches = r.pixelsWide >= 320 && r.pixelsHigh >= 180 &&
                    (r.colorAt(x: 50, y: 40)?.usingColorSpace(.sRGB)?.redComponent ?? 0) > 0.9 &&
                    (r.colorAt(x: 50, y: 40)?.usingColorSpace(.sRGB)?.blueComponent ?? 1) < 0.1 &&
                    (r.colorAt(x: 50, y: 140)?.usingColorSpace(.sRGB)?.blueComponent ?? 0) > 0.9 &&
                    (r.colorAt(x: 50, y: 140)?.usingColorSpace(.sRGB)?.redComponent ?? 1) < 0.1 &&
                    (r.colorAt(x: 240, y: 50)?.usingColorSpace(.sRGB)?.blueComponent ?? 1) < 0.1
                status.stringValue = "Image \(r.pixelsWide)x\(r.pixelsHigh)" + (matches ? " RGB matched" : "")
                preview.image = NSImage(data: data)
            } else { status.stringValue = "No test match" }
        default: return
        }
        if [97,98,101].contains(code) {
            let count = pb.changeCount
            for delay in [0.15, 2.0, 5.0] {
                DispatchQueue.main.asyncAfter(deadline: .now() + delay) {
                    let types = NSPasteboard.general.types ?? []
                    print("after", delay, "changed", NSPasteboard.general.changeCount != count,
                          "empty", types.isEmpty, "image", types.contains(.png) || types.contains(.tiff))
                    fflush(stdout)
                }
            }
        }
        print(status.stringValue)
        fflush(stdout)
    }
    let preview = NSImageView(frame: NSRect(x: 550, y: 8, width: 230, height: 95))
    override func keyDown(with event: NSEvent) {
        guard remote(event) else { return }
        if CommandLine.arguments.contains("--clipboard") {
            let code = event.keyCode
            if CommandLine.arguments.contains("--delayed-copy"), [97,98,101].contains(code) {
                // Isolate copying from the VM automation tool's key handling.
                status.stringValue = "Copy pending"
                DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
                    guard let self, self.window?.isKeyWindow == true else { return }
                    self.sample(code)
                }
            } else { sample(code) }
        }
        if [123,124,125,126].contains(event.keyCode) { arrows += 1 }
        if [36,51,48,53].contains(event.keyCode) { special += 1 }
        mark(event)
        keys += 1
        update()
    }
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if window?.firstResponder === self, remote(event), event.modifierFlags.contains(.command), event.keyCode == 6 {
            mark(event)
            undoCount += 1
            update()
            return true
        }
        // Count copy/paste/cut/select-all without touching the system clipboard.
        if window?.firstResponder === self, remote(event), event.modifierFlags.contains(.command), [0,7,8,9].contains(event.keyCode) {
            if event.keyCode == 9 && CommandLine.arguments.contains("--verify-paste") {
                sample(100)
            }
            mark(event)
            edits += 1
            update()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let target = Target(frame: NSRect(x: 0, y: 0, width: 800, height: 260))
target.summary.frame = NSRect(x: 24, y: 90, width: 755, height: 60)
target.summary.font = .monospacedSystemFont(ofSize: 19, weight: .bold)
target.addSubview(target.summary)
target.status.frame = NSRect(x:24,y:25,width:750,height:44)
target.status.font = .monospacedSystemFont(ofSize:21, weight:.bold)
target.addSubview(target.status)
target.addSubview(target.preview)
target.feedback.isHidden = !CommandLine.arguments.contains("--feedback")
target.feedback.wantsLayer = true
target.feedback.layer?.backgroundColor = NSColor.red.cgColor
target.addSubview(target.feedback)
target.status.isHidden = !CommandLine.arguments.contains("--clipboard")
target.wantsLayer = true
target.layer?.backgroundColor = NSColor.systemTeal.cgColor
let window = NSWindow(contentRect: target.frame, styleMask: [.titled, .closable], backing: .buffered, defer: false)
window.title = "M_RDP Input Test"
if CommandLine.arguments.contains("--editor") {
    // Native responder-chain editing. Keep the counter view out of the
    // editor's key-equivalent path and never log document contents.
    let container = NSView(frame: target.frame)
    let editor = TestEditor(frame: NSRect(x: 24, y: 165, width: 750, height: 75))
    editor.allowsUndo = true
    editor.isRichText = false
    editor.isAutomaticSpellingCorrectionEnabled = false
    editor.font = .monospacedSystemFont(ofSize: 23, weight: .regular)
    container.addSubview(target)
    container.addSubview(editor)
    window.contentView = container
    let menu = NSMenu()
    let edit = NSMenu(title: "Edit")
    menu.addItem(withTitle: "Edit", action: nil, keyEquivalent: "").submenu = edit
    for (title, action, key) in [("Undo", "undo:", "z"), ("Redo", "redo:", "Z"),
                                  ("Select All", "selectAll:", "a"), ("Cut", "cut:", "x"),
                                  ("Copy", "copy:", "c"), ("Paste", "paste:", "v")] {
        edit.addItem(withTitle: title, action: Selector(action), keyEquivalent: key)
    }
    app.mainMenu = menu
} else {
    window.contentView = target
}
window.level = .floating
window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
window.setFrameOrigin(NSPoint(x: 720, y: 675))
window.makeKeyAndOrderFront(nil)
window.makeFirstResponder(target)
app.activate(ignoringOtherApps: true)
target.update()
Timer.scheduledTimer(withTimeInterval: 600, repeats: false) { _ in NSApp.terminate(nil) }
app.run()
