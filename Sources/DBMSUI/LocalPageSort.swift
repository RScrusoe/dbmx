import DBMSFFI
import Foundation

public enum LocalPageSort {
    public static func canSortLocally(cells: [[ExplorerTableCell]], column: Int) -> Bool {
        for row in cells {
            guard row.indices.contains(column) else { return false }
            if row[column].isPreviewLikelyTruncated { return false }
        }
        return true
    }

    public static func sortedRowIndexes(
        cells: [[ExplorerTableCell]],
        column: Int,
        columnType: String?,
        direction: ExplorerTableSortDirection
    ) -> [Int] {
        cells.indices.sorted { lhs, rhs in
            let lhsNull = cells[lhs][column].isNull
            let rhsNull = cells[rhs][column].isNull
            if lhsNull || rhsNull {
                if lhsNull, rhsNull { return lhs < rhs }
                return rhsNull
            }
            let compared = compare(cells[lhs][column], cells[rhs][column], columnType: columnType)
            if compared != 0 { return direction == .ascending ? compared < 0 : compared > 0 }
            return lhs < rhs
        }
    }

    /// Ascending-only value order. NULL placement lives with the caller so
    /// NULLs stay last in both directions.
    static func compare(_ lhs: ExplorerTableCell, _ rhs: ExplorerTableCell, columnType: String?) -> Int {
        if case let .boolean(l) = lhs, case let .boolean(r) = rhs {
            if l == r { return 0 }
            return l ? 1 : -1
        }
        if let l = decimalValue(lhs, columnType: columnType), let r = decimalValue(rhs, columnType: columnType) {
            let compared = l.compare(r)
            if compared != .orderedSame { return compared == .orderedAscending ? -1 : 1 }
            return 0
        }
        if case let .floatingPoint(l) = lhs, case let .floatingPoint(r) = rhs {
            if l.isNaN || r.isNaN {
                if l.isNaN, r.isNaN { return 0 }
                return l.isNaN ? 1 : -1
            }
            if l == r { return 0 }
            return l < r ? -1 : 1
        }
        switch (lhs, rhs) {
        case let (.date(l), .date(r)), let (.dateTime(l), .dateTime(r)), let (.time(l), .time(r)):
            if l == r { return 0 }
            return l < r ? -1 : 1
        case let (.bytes(l, _), .bytes(r, _)):
            if l == r { return 0 }
            return l.lexicographicallyPrecedes(r) ? -1 : 1
        default:
            break
        }
        let l = lhs.displayText
        let r = rhs.displayText
        let compared = l.compare(r, options: [.numeric, .caseInsensitive])
        if compared != .orderedSame { return compared == .orderedAscending ? -1 : 1 }
        return 0
    }

    static func decimalValue(_ cell: ExplorerTableCell, columnType: String?) -> NSDecimalNumber? {
        switch cell {
        case .null, .boolean, .floatingPoint, .bytes:
            return nil
        case let .signedInteger(v):
            return NSDecimalNumber(value: v)
        case let .unsignedInteger(v):
            return NSDecimalNumber(value: v)
        case let .decimal(s):
            return decimalFromText(s)
        case .date, .dateTime, .time:
            return nil
        case let .text(s, _), let .json(s, _):
            guard isNumericColumnType(columnType) else { return nil }
            return decimalFromText(s)
        }
    }

    static func decimalFromText(_ text: String) -> NSDecimalNumber? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let number = NSDecimalNumber(string: trimmed)
        guard number != NSDecimalNumber.notANumber else { return nil }
        return number
    }

    public static func isNumericColumnType(_ type: String?) -> Bool {
        guard let type else { return false }
        let lowered = type.lowercased()
        if lowered == "bool" || lowered == "boolean" || lowered.hasPrefix("tinyint(1)") { return false }
        return ["int", "decimal", "numeric", "float", "double", "real", "bit", "year"]
            .contains { lowered.contains($0) }
    }
}
