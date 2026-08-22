import DBMSFFI
import Foundation

/// Pure helpers behind the right-click "filter by this cell" actions.
///
/// The context menu must act on the raw canonical cell value — never the
/// possibly truncated display preview — so resolution of complete values is
/// part of the action flow rather than menu construction.
public enum CellFilterActions {
    /// Operators offered for a column, respecting its type-scoped set.
    /// Ordered columns exclude the text-only `contains` operator.
    public static func availableOperators(for column: ExplorerColumn?) -> [ExplorerTableFilterOperator] {
        guard isOrdered(column) else {
            return [.equal, .notEqual, .contains]
        }
        return [.equal, .notEqual]
    }

    /// Builds the filter-row mutation for one clicked cell. Returns nil when
    /// no column metadata exists for the clicked position or when the value
    /// needs no row at all (handled by dedicated null items).
    public static func filterRow(
        column: ExplorerColumn?,
        operator chosenOperator: ExplorerTableFilterOperator,
        rawValue: String?
    ) -> CellFilterRowAction? {
        guard let column else { return nil }
        switch chosenOperator {
        case .isNull, .isNotNull:
            return CellFilterRowAction(
                column: column.name,
                operator: chosenOperator,
                value: ""
            )
        default:
            guard let rawValue else { return nil }
            return CellFilterRowAction(
                column: column.name,
                operator: chosenOperator,
                value: rawValue
            )
        }
    }

    /// A ready-to-paste SQL fragment such as ``status = 'paid'`` or
    /// ``note = 'it''s'``. NULL cells produce `column IS NULL`.
    public static func sqlClause(columnName: String, rawValue: String?) -> String {
        guard let rawValue else {
            return "\(quotedIdentifier(columnName)) IS NULL"
        }
        return "\(quotedIdentifier(columnName)) = \(sqlLiteral(rawValue))"
    }

    /// Quotes an identifier for use inside hand-written SQL fragments.
    public static func quotedIdentifier(_ name: String) -> String {
        "`" + name.replacingOccurrences(of: "`", with: "``") + "`"
    }

    /// Produces a single-quoted MySQL string literal.
    public static func sqlLiteral(_ value: String) -> String {
        "'" + value
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "'", with: "''") + "'"
    }

    private static func isOrdered(_ column: ExplorerColumn?) -> Bool {
        guard let type = column?.type.lowercased() else { return false }
        return ["int", "decimal", "numeric", "float", "double", "date", "time", "year"]
            .contains { type.contains($0) }
    }
}

/// One append-only filter-row request produced by a cell action. The caller
/// resolves truncated previews to complete values before constructing this.
public struct CellFilterRowAction: Equatable {
    public let column: String
    public let `operator`: ExplorerTableFilterOperator
    public let value: String

    public init(
        column: String,
        operator chosenOperator: ExplorerTableFilterOperator,
        value: String
    ) {
        self.column = column
        self.`operator` = chosenOperator
        self.value = value
    }
}
