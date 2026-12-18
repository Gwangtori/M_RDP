import CoreGraphics
import Foundation

func window(_ pid: Int, _ box: CGRect, layer: Int = 0) -> [String: Any] {
    [kCGWindowOwnerPID as String: NSNumber(value: pid),
     kCGWindowBounds as String: box.dictionaryRepresentation,
     kCGWindowLayer as String: NSNumber(value: layer)]
}
let desktop = CGRect(x: 0, y: 0, width: 1800, height: 1169)
let guest = window(1, desktop)
let editor = window(2, CGRect(x: 300, y: 200, width: 800, height: 400))
let overlay = window(3, desktop, layer: 25)
let point = CGPoint(x: 900, y: 410)
precondition(GuestWindow.owner(at: point, in: [overlay, guest, editor]) == 1)
precondition(GuestWindow.owner(at: point, in: [overlay, editor, guest]) == 2)
precondition(GuestWindow.owner(at: .zero, in: [editor, guest]) == 1)
precondition(GuestWindow.owner(at: point, in: []) == nil)
print("PASS guest window overlap and topmost target")
let panel = window(4, CGRect(x: 850, y: 300, width: 300, height: 200),
                   layer: Int(CGWindowLevelForKey(.floatingWindow)))
precondition(GuestWindow.owner(at: point, in: [overlay, panel, guest]) == 4)
precondition(GuestWindow.owner(at: .zero, in: [overlay, panel, guest]) == 1)
