import Foundation

/// Runs after clipboard delivery. Only a second Spaces command or an
/// unconfirmed input source change can hold up the head of the FIFO.
@MainActor
final class InputSequencer {
    private struct Entry {
        let kind: Int32
        let post: (Bool) -> Void
    }
    private var pending: [Entry] = []
    private var nextSpace: TimeInterval = 0
    private var ime: (id: String, deadline: TimeInterval)?
    private var wake: DispatchWorkItem?
    private var draining = false
    private let now: () -> TimeInterval
    private let current: () -> String?

    init(now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
         current: @escaping () -> String?) {
        self.now = now
        self.current = current
    }

    func expectSource(_ id: String) {
        ime = (id, now() + 0.120)
    }

    func reset() {
        wake?.cancel()
        wake = nil
        nextSpace = 0
        ime = nil
        let old = pending
        pending.removeAll()
        // Release already posted keys even when focus or the connection is lost.
        for item in old { item.post(item.kind == 3) }
    }

    func submit(_ kind: Int32, _ post: @escaping (Bool) -> Void) {
        if kind == 2 { reset(); post(true); return }
        pending.append(Entry(kind: kind, post: post))
        if wake == nil || pending.count >= 512 { drain() }
    }

    func drain() {
        guard !draining else { return }
        draining = true
        defer { draining = false }
        wake?.cancel()
        wake = nil
        while let item = pending.first {
            let time = now()
            var wait: TimeInterval = 0
            if let target = ime {
                if current() == target.id || time >= target.deadline { ime = nil }
                else { wait = 0.006 }
            }
            if item.kind == 1 { wait = max(wait, nextSpace - time) }
            // Bound memory even if a client floods us while waiting.
            if wait > 0 && pending.count < 512 {
                let task = DispatchWorkItem { [weak self] in self?.drain() }
                wake = task
                DispatchQueue.main.asyncAfter(deadline: .now() + wait, execute: task)
                return
            }
            pending.removeFirst()
            if item.kind == 1 { nextSpace = time + 0.48 }
            item.post(true)
        }
    }
}
