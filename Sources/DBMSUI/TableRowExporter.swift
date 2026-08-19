import DBMSFFI
import Foundation

/// The bounded formats available for exporting the currently loaded rows.
/// Export never asks the database for more rows: callers pass the selected
/// indexes from the visible, already-bounded table snapshot.
public enum TableExportFormat: String, CaseIterable, Sendable, Equatable, Identifiable {
    case json
    case csv
    case insertSQL

    public var id: String { rawValue }

    public var fileExtension: String {
        switch self {
        case .json: "json"
        case .csv: "csv"
        case .insertSQL: "sql"
        }
    }

    public var contentTypeIdentifier: String {
        switch self {
        case .json: "public.json"
        case .csv: "public.comma-separated-values-text"
        case .insertSQL: "public.source-code"
        }
    }
}

public struct TableExportOptions: Sendable, Equatable {
    /// If false, all columns marked as primary keys are omitted. The current
    /// metadata boundary exposes the primary-key marker but not MySQL's
    /// EXTRA=auto_increment flag, so this is the conservative auto-generated
    /// key form until that metadata is added.
    public var includeAutoIncrementPrimaryKey: Bool
    public var includeColumnHeaders: Bool

    public init(
        includeAutoIncrementPrimaryKey: Bool = true,
        includeColumnHeaders: Bool = true
    ) {
        self.includeAutoIncrementPrimaryKey = includeAutoIncrementPrimaryKey
        self.includeColumnHeaders = includeColumnHeaders
    }
}

public enum TableExportError: LocalizedError, Sendable, Equatable {
    case emptySelection
    case invalidSnapshot
    case noColumnsAfterPrimaryKeyExclusion

    public var errorDescription: String? {
        switch self {
        case .emptySelection: "Select at least one row to export."
        case .invalidSnapshot: "The table page is not valid for export."
        case .noColumnsAfterPrimaryKeyExclusion: "The selected export would contain no columns."
        }
    }
}

/// Formats only the rows present in an `ExplorerTableSnapshot`.
///
/// Values use the existing FFI representation (`"NULL"` for SQL NULL). That
/// representation is deliberately translated per format: JSON gets `null`,
/// CSV gets an empty field, and INSERT gets the SQL `NULL` literal.
public enum TableRowExporter {
    public static func render(
        snapshot: ExplorerTableSnapshot,
        selectedRows: IndexSet,
        format: TableExportFormat,
        options: TableExportOptions = .init()
    ) throws -> String {
        let rows = try selectedRowsInBounds(snapshot: snapshot, selectedRows: selectedRows)
        let columns = exportColumns(snapshot: snapshot, options: options)
        guard !columns.isEmpty else { throw TableExportError.noColumnsAfterPrimaryKeyExclusion }

        switch format {
        case .json:
            return try renderJSON(columns: columns, rows: rows)
        case .csv:
            return renderCSV(columns: columns, rows: rows, includeHeader: options.includeColumnHeaders)
        case .insertSQL:
            return renderInsertSQL(table: snapshot.table.name, columns: columns, rows: rows)
        }
    }

    private static func selectedRowsInBounds(
        snapshot: ExplorerTableSnapshot,
        selectedRows: IndexSet
    ) throws -> [[String]] {
        guard !selectedRows.isEmpty else { throw TableExportError.emptySelection }
        guard !snapshot.columns.isEmpty, snapshot.rows.allSatisfy({ $0.count == snapshot.columns.count }) else {
            throw TableExportError.invalidSnapshot
        }
        let rows = selectedRows.compactMap { index -> [String]? in
            guard snapshot.rows.indices.contains(index) else { return nil }
            return snapshot.rows[index]
        }
        guard !rows.isEmpty else { throw TableExportError.emptySelection }
        return rows
    }

    private static func exportColumns(
        snapshot: ExplorerTableSnapshot,
        options: TableExportOptions
    ) -> [(index: Int, column: ExplorerColumn)] {
        snapshot.columns.enumerated().compactMap { index, column in
            guard options.includeAutoIncrementPrimaryKey || !column.isPrimaryKey else { return nil }
            return (index, column)
        }
    }

    private static func renderJSON(
        columns: [(index: Int, column: ExplorerColumn)],
        rows: [[String]]
    ) throws -> String {
        let objects = try rows.map { row -> String in
            let fields = try columns.map { index, column in
                let key = try jsonFragment(column.name)
                let value = try jsonFragment(jsonValue(raw: row[index], type: column.type))
                return "\(key):\(value)"
            }
            return "{\(fields.joined(separator: ","))}"
        }
        return "[\(objects.joined(separator: ","))]"
    }

    private static func renderCSV(
        columns: [(index: Int, column: ExplorerColumn)],
        rows: [[String]],
        includeHeader: Bool
    ) -> String {
        var lines: [String] = []
        if includeHeader {
            lines.append(columns.map { csvField($0.column.name) }.joined(separator: ","))
        }
        for row in rows {
            lines.append(columns.map { csvField(raw: row[$0.index]) }.joined(separator: ","))
        }
        return lines.joined(separator: "\r\n") + "\r\n"
    }

    private static func renderInsertSQL(
        table: String,
        columns: [(index: Int, column: ExplorerColumn)],
        rows: [[String]]
    ) -> String {
        let columnList = columns.map { quoteIdentifier($0.column.name) }.joined(separator: ", ")
        let values = rows.map { row in
            let fields = columns.map { index, column in
                sqlLiteral(raw: row[index], type: column.type)
            }
            return "(\(fields.joined(separator: ", ")))"
        }.joined(separator: ",\n")
        return "INSERT INTO \(quoteIdentifier(table)) (\(columnList)) VALUES\n\(values);\n"
    }

    private static func csvField(raw: String) -> String {
        // Keep SQL NULL distinguishable from the literal string in SQL/JSON,
        // while using the conventional empty CSV field for NULL.
        guard !isNull(raw) else { return "" }
        return csvField(raw)
    }

    private static func csvField(_ value: String) -> String {
        let escaped = value.replacingOccurrences(of: "\"", with: "\"\"")
        guard value.contains(where: { $0 == "," || $0 == "\"" || $0 == "\n" || $0 == "\r" }) else {
            return value
        }
        return "\"\(escaped)\""
    }

    private static func jsonValue(raw: String, type: String) -> Any {
        guard !isNull(raw) else { return NSNull() }
        let normalizedType = type.lowercased()
        if normalizedType.contains("bool") || normalizedType == "tinyint(1)" {
            if raw == "1" || raw.caseInsensitiveCompare("true") == .orderedSame { return true }
            if raw == "0" || raw.caseInsensitiveCompare("false") == .orderedSame { return false }
        }
        let number = NSDecimalNumber(string: raw)
        if isNumericType(normalizedType), number != NSDecimalNumber.notANumber {
            return number
        }
        return raw
    }

    private static func jsonFragment(_ value: Any) throws -> String {
        guard JSONSerialization.isValidJSONObject([value]) else {
            throw TableExportError.invalidSnapshot
        }
        let data = try JSONSerialization.data(
            withJSONObject: value,
            options: [.fragmentsAllowed, .withoutEscapingSlashes]
        )
        guard let string = String(data: data, encoding: .utf8) else {
            throw TableExportError.invalidSnapshot
        }
        return string
    }

    private static func sqlLiteral(raw: String, type: String) -> String {
        guard !isNull(raw) else { return "NULL" }
        let normalizedType = type.lowercased()
        if isNumericType(normalizedType), NSDecimalNumber(string: raw) != NSDecimalNumber.notANumber {
            return raw
        }
        if normalizedType.contains("bool") || normalizedType == "tinyint(1)" {
            if raw == "1" || raw.caseInsensitiveCompare("true") == .orderedSame { return "1" }
            if raw == "0" || raw.caseInsensitiveCompare("false") == .orderedSame { return "0" }
        }
        let escaped = raw
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "'", with: "''")
        return "'\(escaped)'"
    }

    private static func quoteIdentifier(_ identifier: String) -> String {
        "`\(identifier.replacingOccurrences(of: "`", with: "``"))`"
    }

    private static func isNull(_ raw: String) -> Bool {
        raw == "NULL"
    }

    private static func isNumericType(_ type: String) -> Bool {
        ["tinyint", "smallint", "mediumint", "int", "integer", "bigint", "decimal", "numeric", "float", "double", "real"].contains {
            type.contains($0)
        }
    }
}
