import CoreGraphics
import Foundation

/// WindowServer supplies front-to-back bounds in the same coordinates as CGEvent.
enum GuestWindow {
    static func owner(at point: CGPoint, in windows: [[String: Any]]) -> Int32? {
        for window in windows {
            // Floating panels can receive clicks above UTM. Continue to
            // ignore the menu bar and non-interactive status overlays.
            guard let layer = window[kCGWindowLayer as String] as? Int,
                  layer == 0 || layer == Int(CGWindowLevelForKey(.floatingWindow)),
                  let bounds = window[kCGWindowBounds as String] as? NSDictionary,
                  let rect = CGRect(dictionaryRepresentation: bounds), rect.contains(point),
                  let pid = window[kCGWindowOwnerPID as String] as? Int32 else { continue }
            return pid
        }
        return nil
    }
}
