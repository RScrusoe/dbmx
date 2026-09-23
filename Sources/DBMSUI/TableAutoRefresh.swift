import Foundation

/// Fixed opt-in intervals for the bounded per-workspace auto-refresh.
public enum AutoRefreshInterval: Int, CaseIterable, Sendable, Identifiable, Equatable {
    case fiveSeconds = 5
    case tenSeconds = 10
    case thirtySeconds = 30

    public var id: Int { rawValue }
    public var displayName: String { "\(rawValue)s" }
}

/// Pure suspension logic for the per-table-workspace auto-refresh. The view
/// model owns the timer; this type decides whether a tick may fire and what
/// the toggle should display. Off by default; explicit filter application is
/// a forced refresh but does not discard an interval the user enabled.
public struct TableAutoRefresh: Equatable {
    public var interval: AutoRefreshInterval?
    public var isCellEditorOpen: Bool
    public var isQueryRunning: Bool
    public var hasUnappliedFilterEdits: Bool
    public var isWindowVisible: Bool
    /// When the app last went to the background. Nil while foregrounded.
    /// Lets ticks keep firing through brief Cmd-Tab trips instead of
    /// stalling a 5s cadence the moment focus leaves the window.
    public var backgroundedSince: Date?

    /// How long ticks keep firing while the app sits in the background
    /// before the interval pauses itself.
    public static let backgroundGraceInterval: TimeInterval = 300

    public init(
        interval: AutoRefreshInterval? = nil,
        isCellEditorOpen: Bool = false,
        isQueryRunning: Bool = false,
        hasUnappliedFilterEdits: Bool = false,
        isWindowVisible: Bool = true,
        backgroundedSince: Date? = nil
    ) {
        self.interval = interval
        self.isCellEditorOpen = isCellEditorOpen
        self.isQueryRunning = isQueryRunning
        self.hasUnappliedFilterEdits = hasUnappliedFilterEdits
        self.isWindowVisible = isWindowVisible
        self.backgroundedSince = backgroundedSince
    }

    /// True when a tick should trigger an actual refresh right now. A set
    /// interval with any blocking condition means "suspended", not "off".
    public var shouldFire: Bool {
        guard interval != nil else { return false }
        return !isSuspended
    }

    public var isSuspended: Bool {
        isCellEditorOpen || isQueryRunning || hasUnappliedFilterEdits || !isWindowVisible
    }

    public var isActive: Bool { interval != nil }

    /// True once the app has sat in the background past the grace interval.
    /// A hidden app with no stamp (never observed going background) counts as
    /// held immediately, which keeps direct struct construction suspended.
    public func isBackgroundHeld(now: Date = Date()) -> Bool {
        guard !isWindowVisible else { return false }
        guard let backgroundedSince else { return true }
        return now.timeIntervalSince(backgroundedSince) >= Self.backgroundGraceInterval
    }

    /// Grace-aware suspension: what actually gates a tick and the pill.
    public func isSuspended(now: Date) -> Bool {
        isCellEditorOpen || isQueryRunning || hasUnappliedFilterEdits || isBackgroundHeld(now: now)
    }

    /// Why ticks are currently held, most actionable first, so the footer
    /// pill can name the cause instead of showing a bare "paused". Takes the
    /// timeline's `now` so the pill flips to "app in background" exactly when
    /// the grace interval elapses.
    public func pauseReasons(now: Date = Date()) -> [AutoReloadPauseReason] {
        var reasons: [AutoReloadPauseReason] = []
        if hasUnappliedFilterEdits { reasons.append(.unappliedFilters) }
        if isQueryRunning { reasons.append(.queryRunning) }
        if isCellEditorOpen { reasons.append(.cellEditorOpen) }
        if isBackgroundHeld(now: now) { reasons.append(.appHidden) }
        return reasons
    }

    public func with(
        isCellEditorOpen: Bool? = nil,
        isQueryRunning: Bool? = nil,
        hasUnappliedFilterEdits: Bool? = nil,
        isWindowVisible: Bool? = nil,
        backgroundedSince: Date?? = nil
    ) -> TableAutoRefresh {
        var updated = self
        updated.isCellEditorOpen = isCellEditorOpen ?? self.isCellEditorOpen
        updated.isQueryRunning = isQueryRunning ?? self.isQueryRunning
        updated.hasUnappliedFilterEdits = hasUnappliedFilterEdits ?? self.hasUnappliedFilterEdits
        updated.isWindowVisible = isWindowVisible ?? self.isWindowVisible
        if let backgroundedSince { updated.backgroundedSince = backgroundedSince }
        return updated
    }
}

/// One named cause of a held auto-refresh tick. Surfaced in the footer pill
/// so a pause always explains itself.
public enum AutoReloadPauseReason: String, Sendable, CaseIterable, Equatable {
    case unappliedFilters
    case queryRunning
    case cellEditorOpen
    case appHidden

    public var shortLabel: String {
        switch self {
        case .unappliedFilters: "unapplied filter edits"
        case .queryRunning: "query running"
        case .cellEditorOpen: "cell editor open"
        case .appHidden: "app in background"
        }
    }
}

/// A cancellable handle returned by the auto-refresh scheduler. Keeping this
/// as a tiny closure-backed value lets tests drive ticks deterministically
/// without waiting on wall-clock time, while production still uses a sleeping
/// task.
struct AutoRefreshTimerHandle: Sendable {
    private let cancellation: @Sendable () -> Void

    init(cancellation: @escaping @Sendable () -> Void) {
        self.cancellation = cancellation
    }

    func cancel() {
        cancellation()
    }
}

@MainActor
protocol AutoRefreshScheduler {
    func schedule(
        interval: AutoRefreshInterval,
        action: @escaping @MainActor () -> Void
    ) -> AutoRefreshTimerHandle
}

/// The application scheduler. It deliberately invokes the refresh action on
/// the main actor, where ExplorerViewModel owns its state, while the sleep
/// itself suspends without blocking the UI thread.
@MainActor
struct TaskAutoRefreshScheduler: AutoRefreshScheduler {
    func schedule(
        interval: AutoRefreshInterval,
        action: @escaping @MainActor () -> Void
    ) -> AutoRefreshTimerHandle {
        let task = Task { @MainActor in
            while !Task.isCancelled {
                do {
                    try await Task.sleep(nanoseconds: UInt64(interval.rawValue) * 1_000_000_000)
                } catch {
                    return
                }
                guard !Task.isCancelled else { return }
                action()
            }
        }
        return AutoRefreshTimerHandle(cancellation: { task.cancel() })
    }
}
