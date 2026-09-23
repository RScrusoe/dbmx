import Foundation

/// Keyboard/pointer highlight state for the command palette result list.
///
/// Two behaviors this pins down: pointer hover must never yank the scroll
/// position (only keyboard moves request a scroll), and the highlighted index
/// must stay inside the result list when an async catalog load replaces it.
public struct PaletteHighlight: Equatable, Sendable {
    public private(set) var index: Int
    /// True when the list should scroll to `index`. Set only by keyboard
    /// moves; hover and external resets never scroll.
    public private(set) var shouldScroll: Bool

    public init(index: Int = 0) {
        self.index = index
        self.shouldScroll = false
    }

    public mutating func reset() {
        index = 0
        shouldScroll = false
    }

    /// Arrow-key step with wraparound. Requests a scroll to the new row.
    public mutating func move(delta: Int, count: Int) {
        guard count > 0 else { return }
        index = ((index + delta) % count + count) % count
        shouldScroll = true
    }

    /// Pointer hover highlights without scrolling, so wheel-scrolling the list
    /// is never fought by a scroll-to-highlight.
    public mutating func hover(index newIndex: Int, count: Int) {
        guard count > 0, (0..<count).contains(newIndex) else { return }
        index = newIndex
        shouldScroll = false
    }

    /// Keeps the highlight valid after the result list shrinks or empties
    /// underneath it (async catalog loads, layer switches).
    public mutating func clamp(count: Int) {
        if count <= 0 {
            index = 0
        } else {
            index = min(max(index, 0), count - 1)
        }
        shouldScroll = false
    }

    public mutating func consumeScrollRequest() {
        shouldScroll = false
    }
}
