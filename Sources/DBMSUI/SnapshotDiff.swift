import DBMSFFI
import Foundation

/// One highlighted cell of the new snapshot.
public struct SnapshotDiffCell: Equatable, Hashable, Sendable {
    public let row: Int
    public let column: Int

    public init(row: Int, column: Int) {
        self.row = row
        self.column = column
    }
}

/// The visual-only result of comparing two consecutive pages fetched with an
/// identical browse request. Copies, exports, and edits always read the new
/// snapshot; this type exists purely so the grid can tint what changed.
public struct SnapshotDiff: Equatable, Sendable {
    /// Page-local indexes of rows absent from the previous snapshot.
    public let addedRowIndexes: IndexSet
    /// Cells whose canonical value changed between the two pages.
    public let changedCells: [SnapshotDiffCell]
    /// O(1) membership for the per-cell render path; derived from `changedCells`.
    public let changedCellSet: Set<SnapshotDiffCell>

    public init(addedRowIndexes: IndexSet, changedCells: [SnapshotDiffCell] = []) {
        self.addedRowIndexes = addedRowIndexes
        self.changedCells = changedCells
        self.changedCellSet = Set(changedCells)
    }
}

public enum SnapshotDiffer {
    /// Diffs two pages of the same table by primary-key tuple.
    ///
    /// Returns nil when either page lacks primary-key columns — PK-less
    /// tables skip highlighting safely and refresh behaves exactly as before.
    public static func diff(previous: ExplorerTableSnapshot, current: ExplorerTableSnapshot) -> SnapshotDiff? {
        let primaryKeyIndexes = current.columns.enumerated()
            .filter { $0.element.isPrimaryKey }
            .map(\.offset)
        guard !primaryKeyIndexes.isEmpty else { return nil }

        let changedColumns = current.columns.indices

        var previousByPrimaryKey: [[ExplorerTableCell]: Int] = [:]
        for (rowIndex, row) in previous.cells.enumerated() where row.count == current.columns.count {
            let key = primaryKeyIndexes.map { row[$0] }
            previousByPrimaryKey[key] = rowIndex
        }

        var added = IndexSet()
        var changed: [SnapshotDiffCell] = []
        for (rowIndex, row) in current.cells.enumerated() {
            let key = primaryKeyIndexes.map { row[$0] }
            guard let oldRowIndex = previousByPrimaryKey[key] else {
                added.insert(rowIndex)
                continue
            }
            let oldRow = previous.cells[oldRowIndex]
            for columnIndex in changedColumns where oldRow[columnIndex] != row[columnIndex] {
                changed.append(SnapshotDiffCell(row: rowIndex, column: columnIndex))
            }
        }
        // Deleted rows simply disappear; they are not marked.
        return SnapshotDiff(addedRowIndexes: added, changedCells: changed)
    }

    /// Diffing is meaningful only between pages fetched with the same
    /// request shape (offset, size, sort, filters) for the same table.
    public static func requestsMatch(
        _ previous: ExplorerTableBrowseRequest?,
        _ current: ExplorerTableBrowseRequest,
        table previousTable: ExplorerTable?,
        table currentTable: ExplorerTable
    ) -> Bool {
        guard let previous else { return false }
        return previous == current && previousTable == currentTable
    }
}
