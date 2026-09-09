import DBMSFFI
import Foundation

/// A complete, immutable, bounded page passed to AppKit in one operation.
/// The table view never consults the engine while rendering a cell.
public struct TableGridSnapshot: Sendable, Equatable {
    public let columns: [ExplorerColumn]
    public let cells: [[ExplorerTableCell]]
    /// The source snapshot's table identity when this grid was created from a
    /// live page; nil for fixture-constructed grids.
    public let sourceTable: ExplorerTable?
    /// Fetch time of the source live page. Live snapshots are unique per
    /// fetch, so this acts as a cheap render identity; nil for fixture grids.
    public let loadedAt: Date?

    /// Compatibility display projection used by fixture tests and clipboard
    /// formatting. The AppKit data source reads `cells` directly so live page
    /// updates do not build a second full string matrix.
    public var rows: [[String]] {
        cells.map { $0.map(\.displayText) }
    }

    public init(columns: [ExplorerColumn], rows: [[String]], sourceTable: ExplorerTable? = nil) {
        precondition(!columns.isEmpty, "A table snapshot must contain a column")
        assert(rows.allSatisfy { $0.count == columns.count }, "Every row must match the columns")
        self.columns = columns
        self.cells = rows.map {
            $0.map { $0 == "NULL" ? .null : .text($0, truncated: false) }
        }
        self.sourceTable = sourceTable
        self.loadedAt = nil
    }

    public init(snapshot: ExplorerTableSnapshot) {
        precondition(!snapshot.columns.isEmpty, "A table snapshot must contain a column")
        assert(
            snapshot.cells.allSatisfy { $0.count == snapshot.columns.count },
            "Every row must match the columns"
        )
        self.columns = snapshot.columns
        self.cells = snapshot.cells
        self.sourceTable = snapshot.table
        self.loadedAt = snapshot.loadedAt
    }

    /// A row-filtered projection of a live page (e.g. the in-page find lens).
    /// Shares the source identity so the grid keeps its columns and widths;
    /// the differing row count reads as a new rendered page upstream.
    public init(
        columns: [ExplorerColumn],
        cells: [[ExplorerTableCell]],
        sourceTable: ExplorerTable? = nil,
        loadedAt: Date? = nil
    ) {
        precondition(!columns.isEmpty, "A table snapshot must contain a column")
        assert(cells.allSatisfy { $0.count == columns.count }, "Every row must match the columns")
        self.columns = columns
        self.cells = cells
        self.sourceTable = sourceTable
        self.loadedAt = loadedAt
    }

    /// O(1)-ish equivalence for the AppKit update path. SwiftUI re-delivers
    /// the same snapshot on every unrelated state change; comparing full cell
    /// matrices there costs O(cells) on the main thread. Live pages compare
    /// by fetch identity instead; fixture grids fall back to deep equality.
    func isSameRenderedPage(as other: TableGridSnapshot) -> Bool {
        if let loadedAt, let otherLoadedAt = other.loadedAt {
            return loadedAt == otherLoadedAt
                && sourceTable == other.sourceTable
                && columns == other.columns
                && cells.count == other.cells.count
        }
        return self == other
    }

    public static let sample = TableGridSnapshot(
        columns: [
            ExplorerColumn(name: "Tenant", type: "VARCHAR", isNullable: false),
            ExplorerColumn(name: "Table", type: "VARCHAR", isNullable: false),
            ExplorerColumn(name: "Rows", type: "BIGINT", isNullable: false)
        ],
        rows: [
            ["acme", "users", "128"],
            ["globex", "orders", "64"],
            ["initech", "events", "256"]
        ]
    )
}

/// Compatibility alias retained while the fixture-specific smoke tests migrate.
public typealias FixtureTableSnapshot = TableGridSnapshot
