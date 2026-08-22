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
/// the toggle should display. Off by default, resets when filters change.
public struct TableAutoRefresh: Equatable {
    public var interval: AutoRefreshInterval?
    public var isCellEditorOpen: Bool
    public var isQueryRunning: Bool
    public var hasUnappliedFilterEdits: Bool
    public var isWindowVisible: Bool

    public init(
        interval: AutoRefreshInterval? = nil,
        isCellEditorOpen: Bool = false,
        isQueryRunning: Bool = false,
        hasUnappliedFilterEdits: Bool = false,
        isWindowVisible: Bool = true
    ) {
        self.interval = interval
        self.isCellEditorOpen = isCellEditorOpen
        self.isQueryRunning = isQueryRunning
        self.hasUnappliedFilterEdits = hasUnappliedFilterEdits
        self.isWindowVisible = isWindowVisible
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

    public func with(
        isCellEditorOpen: Bool? = nil,
        isQueryRunning: Bool? = nil,
        hasUnappliedFilterEdits: Bool? = nil,
        isWindowVisible: Bool? = nil
    ) -> TableAutoRefresh {
        var updated = self
        updated.isCellEditorOpen = isCellEditorOpen ?? self.isCellEditorOpen
        updated.isQueryRunning = isQueryRunning ?? self.isQueryRunning
        updated.hasUnappliedFilterEdits = hasUnappliedFilterEdits ?? self.hasUnappliedFilterEdits
        updated.isWindowVisible = isWindowVisible ?? self.isWindowVisible
        return updated
    }
}
