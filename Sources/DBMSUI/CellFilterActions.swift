import DBMSFFI
import Foundation

/// Pure helpers behind the right-click "filter by this cell" actions.
///
/// The context menu must act on the raw canonical cell value — never the
/// possibly truncated display preview — so resolution of complete values is
/// part of the action flow rather than menu construction.
public enum CellFilterActions {
    public static func availableOperators(for column: ExplorerColumn?) -> [ExplorerTableFilterOperator] {
        guard let column else { return [.equal, .notEqual, .inList, .notInList, .isNull, .isNotNull] }
        let nulls: [ExplorerTableFilterOperator] = column.isNullable ? [.isNull, .isNotNull] : []
        let type = column.type.lowercased()
        if type == "bool" || type == "boolean" || type.hasPrefix("tinyint(1)") {
            return [.isTrue, .isFalse, .equal, .notEqual] + nulls
        }
        if type == "json" {
            return [.jsonContains, .jsonDoesNotContain, .hasJsonPath, .doesNotHaveJsonPath, .equal, .notEqual] + nulls
        }
        if ["int", "decimal", "numeric", "float", "double", "real", "date", "time", "year", "bit"]
            .contains(where: type.contains) {
            return [.equal, .notEqual, .inList, .notInList, .greaterThan, .greaterOrEqual, .lessThan, .lessOrEqual, .between, .notBetween] + nulls
        }
        if ["binary", "blob", "geometry", "point", "linestring", "polygon"]
            .contains(where: type.contains) {
            return [.equal, .notEqual, .inList, .notInList] + nulls
        }
        return [
            .contains, .doesNotContain,
            .startsWith, .doesNotStartWith,
            .endsWith, .doesNotEndWith,
            .equal, .notEqual, .inList, .notInList,
            .matchesRegex, .doesNotMatchRegex,
            .isEmpty, .isNotEmpty,
        ] + nulls
    }

    public static func cellValueOperators(for column: ExplorerColumn?) -> [ExplorerTableFilterOperator] {
        availableOperators(for: column).filter { $0.requiresValue && !$0.requiresSecondValue }
    }

    public static func defaultOperator(for column: ExplorerColumn?) -> ExplorerTableFilterOperator {
        let available = availableOperators(for: column)
        return available.contains(.equal) ? .equal : (available.first ?? .equal)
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
        case .isNull, .isNotNull, .isEmpty, .isNotEmpty, .isTrue, .isFalse:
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
