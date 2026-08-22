import DBMSFFI
import Foundation

/// One visited table browse view, pinned to the tab (context) that showed it
/// so back/forward can restore the exact view, even across tabs.
public struct TableHistoryEntry: Equatable {
    public let contextID: UUID
    public let table: ExplorerTable

    public init(contextID: UUID, table: ExplorerTable) {
        self.contextID = contextID
        self.table = table
    }
}

/// Bounded back/forward navigation over visited table views.
///
/// Two stacks with hard stops at both ends: at the newest view forward is
/// empty and at the oldest view back is empty; there is no wrap-around. The
/// stacks are capped well above the few entries a debugging session cycles
/// through so memory stays flat during long sessions.
public struct TableNavigationHistory: Equatable {
    /// Retention comfortably exceeds the 5–10 recent tables users cycle
    /// through while debugging.
    public static let capacity = 50

    public private(set) var backStack: [TableHistoryEntry] = []
    public private(set) var forwardStack: [TableHistoryEntry] = []

    public init() {}

    public var canGoBack: Bool { !backStack.isEmpty }
    public var canGoForward: Bool { !forwardStack.isEmpty }

    /// Records a move to a different table. Only genuine table changes create
    /// entries; revisiting the same table in any tab never does. A new branch
    /// discards the forward stack.
    public mutating func recordVisit(_ entry: TableHistoryEntry, comingFrom previous: TableHistoryEntry?) {
        guard let previous, previous.table != entry.table else { return }
        backStack.append(previous)
        if backStack.count > Self.capacity {
            backStack.removeFirst(backStack.count - Self.capacity)
        }
        forwardStack.removeAll()
    }

    /// Pops the oldest reachable entry one step back, moving `current` onto
    /// the forward stack. Unreachable entries above the destination (closed
    /// tab, or tab since moved to another database) are dropped. Returns nil,
    /// leaving the stack untouched apart from dropping unreachable entries,
    /// when no reachable entry exists.
    public mutating func stepBack(
        current: TableHistoryEntry?,
        isReachable: (TableHistoryEntry) -> Bool
    ) -> TableHistoryEntry? {
        guard let index = backStack.lastIndex(where: isReachable) else {
            backStack.removeAll()
            return nil
        }
        let destination = backStack[index]
        backStack.removeSubrange(index...)
        if let current { forwardStack.append(current) }
        return destination
    }

    /// Mirror of `stepBack` for the forward direction.
    public mutating func stepForward(
        current: TableHistoryEntry?,
        isReachable: (TableHistoryEntry) -> Bool
    ) -> TableHistoryEntry? {
        guard let index = forwardStack.lastIndex(where: isReachable) else {
            forwardStack.removeAll()
            return nil
        }
        let destination = forwardStack[index]
        forwardStack.removeSubrange(index...)
        if let current { backStack.append(current) }
        return destination
    }

    /// Drops entries that reference contexts which no longer exist.
    public mutating func pruneContexts(notIn validIDs: Set<UUID>) {
        backStack.removeAll { !validIDs.contains($0.contextID) }
        forwardStack.removeAll { !validIDs.contains($0.contextID) }
    }

    /// All visited entries newest-first for palette-style "Recent
    /// Destinations": back stack from most recent to oldest, then forward
    /// stack, deduplicated by table so each destination appears once.
    public func recentEntries(limit: Int = 10) -> [TableHistoryEntry] {
        var seen = Set<String>()
        var entries: [TableHistoryEntry] = []
        for entry in backStack.reversed() + forwardStack.reversed() {
            guard seen.insert(entry.table.id).inserted else { continue }
            entries.append(entry)
            if entries.count == limit { break }
        }
        return entries
    }
}
