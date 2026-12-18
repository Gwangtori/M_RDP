// Manual integration test. Run only with a trusted RDP peer and an empty
// Mac clipboard. The remote peer can receive the synthetic test string.
// No global keyboard events, input monitoring or foreground window.
import AppKit

guard CommandLine.arguments.dropFirst().elementsEqual(["--empty-general-pasteboard"]) else {
    print("Requires --empty-general-pasteboard on a test Mac")
    exit(2)
}
let app = NSApplication.shared
let board = NSPasteboard.general
let menu = NSMenu()
menu.autoenablesItems = false
let editor = NSTextView(frame: NSRect(x: 0, y: 0, width: 400, height: 200))
editor.isRichText = false
for (key, action) in [("a", "selectAll:"), ("x", "cut:"), ("c", "copy:"), ("v", "paste:")] {
    let item = menu.addItem(withTitle: action, action: Selector(action), keyEquivalent: key)
    item.target = editor
}

func invoke(_ key: String, _ code: UInt16) {
    let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .command,
        timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: 0, context: nil,
        characters: key, charactersIgnoringModifiers: key, isARepeat: false, keyCode: code)!
    precondition(menu.performKeyEquivalent(with: event))
}

func verify(_ value: String, _ generation: Int, _ step: String) {
    usleep(200_000)
    guard board.changeCount == generation, board.string(forType: .string) == value,
          board.changeCount == generation else {
        print("Ownership or test data changed after", step)
        exit(1)
    }
}

for i in 1...10 {
    guard board.types?.isEmpty == true else { print("Clipboard occupied, stopping"); exit(2) }
    let value = "M_RDP 한글 " + String(i)
    editor.string = value
    invoke("a", 0)
    precondition(editor.selectedRange().length == value.utf16.count)
    invoke("c", 8)
    verify(value, board.changeCount, "copy")
    invoke("x", 7)
    let generation = board.changeCount
    verify(value, generation, "cut")
    precondition(editor.string.isEmpty)
    invoke("v", 9)
    guard editor.string == value, board.changeCount == generation else { print("Paste failed"); exit(1) }
    board.clearContents()
}
print("PASS 10 AppKit select/copy/cut/paste cycles")
