import DBMSFFI
import Foundation

/// A complete, immutable, bounded page passed to AppKit in one operation.
/// The table view never consults the engine while rendering a cell.
public struct TableGridSnapshot: Sendable, Equatable {
    public let columns: [ExplorerColumn]
    public let rows: [[String]]

    public init(columns: [ExplorerColumn], rows: [[String]]) {
        precondition(!columns.isEmpty, "A table snapshot must contain a column")
        precondition(rows.allSatisfy { $0.count == columns.count }, "Every row must match the columns")
        self.columns = columns
        self.rows = rows
    }

    public init(snapshot: ExplorerTableSnapshot) {
        self.init(columns: snapshot.columns, rows: snapshot.rows)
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
