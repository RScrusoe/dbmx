import AppKit
import Foundation

/// Columns picked in the grid header. Rows keep using NSTableView's own
/// selection; an export or copy covers the cross product of the selected rows
/// and the selected columns. An empty column selection means every column,
/// which is how the grid behaved before column selection existed.
public struct GridColumnSelection: Equatable, Sendable {
    public enum Gesture: Equatable, Sendable {
        /// Menu "Select Column": exactly one column.
        case replace
        /// ⌘-click: adds or removes one column and leaves the rest alone.
        case toggle
        /// ⇧-click: every column between the anchor and the clicked column.
        case extend
    }

    public private(set) var indexes = IndexSet()
    /// Where the last gesture started. ⇧-click ranges from here, so repeated
    /// ⇧-clicks re-range from the same origin instead of drifting.
    public private(set) var anchor: Int?

    public init() {}

    private init(indexes: IndexSet, anchor: Int?) {
        self.indexes = indexes
        self.anchor = anchor
    }

    public var isEmpty: Bool { indexes.isEmpty }

    /// Nil means "every column", matching the exporter and clipboard contract.
    public var exportColumnIndexes: IndexSet? { indexes.isEmpty ? nil : indexes }

    /// ⌘ wins over ⇧ so a ⌘⇧-click adds a column instead of replacing the
    /// range. A plain click returns nil and keeps the header's sort menu.
    public static func gesture(for modifiers: NSEvent.ModifierFlags) -> Gesture? {
        if modifiers.contains(.command) { return .toggle }
        if modifiers.contains(.shift) { return .extend }
        return nil
    }

    public func applying(_ gesture: Gesture, to column: Int) -> GridColumnSelection {
        switch gesture {
        case .replace:
            GridColumnSelection(indexes: IndexSet(integer: column), anchor: column)
        case .toggle:
            toggled(column)
        case .extend:
            extended(to: column)
        }
    }

    private func toggled(_ column: Int) -> GridColumnSelection {
        var updated = indexes
        if updated.contains(column) {
            updated.remove(column)
        } else {
            updated.insert(column)
        }
        return GridColumnSelection(indexes: updated, anchor: column)
    }

    private func extended(to column: Int) -> GridColumnSelection {
        let origin = anchor ?? column
        let range = min(origin, column)...max(origin, column)
        return GridColumnSelection(indexes: IndexSet(integersIn: range), anchor: origin)
    }
}
