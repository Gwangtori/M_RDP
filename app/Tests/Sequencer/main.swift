// swiftc -parse-as-library app/Sources/MRDP/InputSequencer.swift app/Tests/Sequencer/main.swift -o /tmp/input-sequence
import Foundation

@main struct Test {
    @MainActor static func main() async {
        for kind: Int32 in 0...3 {
            precondition(InputSequencer.accepts(kind, epoch: 1, current: 1))
            precondition(InputSequencer.accepts(kind, epoch: 1, current: 2) == (kind >= 2))
        }
        var t = 1.0
        var source = "ABC"
        var events: [String] = []
        let queue = InputSequencer(now: { t }, current: { source })
        func add(_ kind: Int32, _ name: String) {
            queue.submit(kind) { events.append($0 ? name : "cancel " + name) }
        }
        add(1,"left")
        add(3,"up")
        add(0,"edit")
        add(1,"right")
        add(3,"up")
        add(1,"left")
        precondition(events == ["left","up","edit"])
        t += 0.30
        queue.spaceChanged()
        precondition(events.last == "edit")
        t += 0.05
        queue.drain()
        precondition(events.suffix(2) == ["right","up"])
        t += 0.53
        queue.drain()
        precondition(events.last == "left")
        add(1,"right")
        add(3,"release")
        add(2,"sync")
        precondition(events.suffix(3) == ["cancel right","release","sync"])
        queue.expectSource("Korean")
        add(0,"typing")
        t += 0.02
        queue.drain()
        precondition(events.last == "sync")
        source = "Korean"
        queue.drain()
        precondition(events.last == "typing")
        queue.expectSource("ABC")
        add(0,"timeout")
        t += 0.121
        queue.drain()
        precondition(events.last == "timeout")
        var attempts = 0
        queue.expectSource("ABC") { attempts += 1; source = "ABC" }
        add(0,"after retry")
        t += 0.041
        queue.drain()
        precondition(events.last == "after retry" && attempts == 1)
        queue.expectSource("Korean") { attempts += 1 }
        t += 0.041
        queue.drain()
        t += 0.041
        queue.drain()
        precondition(attempts == 2)
        queue.reset()
        queue.expectSource("Korean") { attempts += 1 }
        queue.reset()
        t += 0.2
        queue.drain()
        precondition(attempts == 2)
        var copied = false
        queue.expectCopy { copied }
        add(3, "copyUp")
        queue.submit(0, paste: true) { if $0 { events.append("paste") } }
        add(3, "pasteUp")
        precondition(events.last == "copyUp")
        copied = true
        queue.drain()
        precondition(events.suffix(2) == ["paste", "pasteUp"])
        queue.expectCopy { false }
        queue.submit(0, paste: true) { if $0 { events.append("timeoutPaste") } }
        t += 0.081
        queue.drain()
        precondition(events.last == "timeoutPaste")
        queue.expectCopy { false }
        queue.submit(0, paste: true) { events.append($0 ? "leak" : "cancelled") }
        queue.reset()
        precondition(events.last == "cancelled")
        for n in 0..<50 {
            add(1, "space-\(n)")
            add(3, "up-\(n)")
        }
        for n in 0..<50 {
            precondition(events.last == "up-\(n)")
            t += 0.30
            precondition(queue.spaceChanged())
            precondition(!queue.spaceChanged())
            t += 0.05
            queue.drain()
        }
        queue.reset()
        queue.localGuest = true
        events.removeAll()
        for index in 0..<4 {
            add(1, "space-\(index)")
            add(3, "release-\(index)")
            t += 0.039
        }
        precondition(events.isEmpty)
        t += 0.010
        queue.drain()
        precondition(events.isEmpty)
        t += 0.100
        queue.drain()
        for index in 0..<4 {
            t += 0.55
            queue.drain()
            precondition(events.count == (index + 1) * 2)
            precondition(events.last == "release-\(index)")
            t += 0.50
            precondition(queue.spaceChanged())
            t += 0.05
            queue.drain()
        }
        add(1, "cancelled")
        queue.reset()
        precondition(events.last == "cancel cancelled")
        add(0, "instant")
        precondition(events.last == "instant")
        queue.reset()
        events.removeAll()
        for n in 0..<6 {
            add(1, "burst-\(n)")
            t += 0.060
        }
        precondition(events.isEmpty)
        t += 0.001
        queue.drain()
        precondition(events == ["burst-0"])
        queue.reset()
        let real = InputSequencer(current: { nil })
        var posted = 0
        real.submit(1) { if $0 { posted += 1 } }
        real.submit(1) { if $0 { posted += 1 } }
        precondition(posted == 1)
        try? await Task.sleep(nanoseconds: 650_000_000)
        precondition(posted == 2)
        print("FIFO, reset, IME confirmation, timeout and delayed delivery passed")
    }
}
