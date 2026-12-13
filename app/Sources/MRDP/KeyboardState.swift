import IOKit
import IOKit.hid

/// Mac Caps Lock(대문자 고정) 상태 제어 (PLAN.md 4.3).
/// Windows의 Caps Lock은 한/영 전환에 쓰므로, Mac Caps Lock은 Shift+Caps Lock일 때만 바꾼다.
enum KeyboardState {
    private static func withHIDSystem(_ body: (io_connect_t) -> Void) {
        let service = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching(kIOHIDSystemClass))
        guard service != 0 else { return }
        defer { IOObjectRelease(service) }
        var connect: io_connect_t = 0
        guard IOServiceOpen(service, mach_task_self_, UInt32(kIOHIDParamConnectType), &connect) == KERN_SUCCESS else {
            return
        }
        defer { IOServiceClose(connect) }
        body(connect)
    }

    static var capsLockOn: Bool {
        var state = false
        withHIDSystem { IOHIDGetModifierLockState($0, Int32(kIOHIDCapsLockState), &state) }
        return state
    }

    static func setCapsLock(_ on: Bool) {
        withHIDSystem { IOHIDSetModifierLockState($0, Int32(kIOHIDCapsLockState), on) }
    }

    static func toggleCapsLock() {
        setCapsLock(!capsLockOn)
    }
}
