import Foundation

/// Keep input in wire order while Spaces, the input source or a copy settles.
@MainActor
final class InputSequencer {
    nonisolated static func accepts(_ kind: Int32, epoch: UInt64, current: UInt64) -> Bool {
        kind == 2 || kind == 3 || epoch == current
    }

    private struct Entry {
        let kind: Int32
        let paste: Bool
        let post: (Bool) -> Void
    }
    private var pending: [Entry] = []
    // A local VM loses keyboard focus as soon as its own Space moves.
    // Only that peer needs a short window to receive the rest of a burst.
    var localGuest = false
    private var burstLimit: TimeInterval?
    private var nextSpace: TimeInterval = 0
    private var spaceStarted: TimeInterval?
    private var copy: (deadline: TimeInterval, ready: () -> Bool)?
    private var ime: (id: String, retryAt: TimeInterval, deadline: TimeInterval, retry: (() -> Void)?)?
    private var wake: DispatchWorkItem?
    private var draining = false
    private let now: () -> TimeInterval
    private let current: () -> String?

    init(now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
         current: @escaping () -> String?) {
        self.now = now
        self.current = current
    }

    func expectSource(_ id: String, retry: (() -> Void)? = nil) {
        let start = now()
        ime = (id, start + 0.040, start + 0.120, retry)
        // Confirm even if no following key arrives. Never toggle a second time.
        if !draining { drain() }
    }

    @discardableResult
    func spaceChanged() -> Bool {
        guard let start = spaceStarted, now() <= nextSpace else { return false }
        spaceStarted = nil
        // A notification may arrive early in the animation. Give the
        // compositor two more frames, without waiting the full timeout.
        nextSpace = min(nextSpace, max(start + 0.25, now() + 0.040))
        if !pending.isEmpty { drain() }
        return true
    }

    func expectCopy(ready: @escaping () -> Bool) {
        copy = (now() + 0.080, ready)
    }

    func reset() {
        wake?.cancel()
        wake = nil
        nextSpace = 0
        burstLimit = nil
        spaceStarted = nil
        copy = nil
        ime = nil
        let old = pending
        pending.removeAll()
        // Release already posted keys even when focus or the connection is lost.
        for item in old { item.post(item.kind == 3) }
    }

    func submit(_ kind: Int32, paste: Bool = false, _ post: @escaping (Bool) -> Void) {
        if kind == 2 { reset(); post(true); return }
        if kind == 1 && localGuest {
            let time = now()
            if let limit = burstLimit {
                // Don't let the first switch take focus in the middle of a
                // burst. A held key cannot extend the deadline indefinitely.
                nextSpace = min(limit, max(nextSpace, time + 0.140))
            } else if pending.isEmpty && time >= nextSpace {
                spaceStarted = nil
                burstLimit = time + 0.360
                nextSpace = time + 0.160
            }
        }
        pending.append(Entry(kind: kind, paste: paste, post: post))
        if wake == nil || pending.count >= 512 { drain() }
    }

    func drain() {
        guard !draining else { return }
        draining = true
        defer { draining = false }
        wake?.cancel()
        wake = nil
        while !pending.isEmpty || ime != nil {
            let time = now()
            var wait: TimeInterval = 0
            if let target = ime {
                if current() == target.id || time >= target.deadline { ime = nil }
                else {
                    if time >= target.retryAt, let retry = target.retry {
                        ime?.retry = nil
                        retry()
                        continue
                    }
                    wait = 0.006
                }
            }
            if pending.first?.kind == 1 { wait = max(wait, nextSpace - time) }
            if pending.first?.paste == true, let target = copy {
                if time >= target.deadline || target.ready() { copy = nil }
                else { wait = max(wait, 0.004) }
            }
            // Bound memory even if a client floods us while waiting.
            if wait > 0 && pending.count < 512 {
                let task = DispatchWorkItem { [weak self] in self?.drain() }
                wake = task
                DispatchQueue.main.asyncAfter(deadline: .now() + wait, execute: task)
                return
            }
            guard !pending.isEmpty else { return }
            let item = pending.removeFirst()
            if item.kind == 1 {
                burstLimit = nil
                spaceStarted = time
                nextSpace = time + (localGuest ? 1.25 : 0.52)
            }
            item.post(true)
        }
    }
}
