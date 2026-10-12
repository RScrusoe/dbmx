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
/// Values retain their Rust/Swift cell type. The legacy string initializer for
/// `ExplorerTableSnapshot` still works for fixtures, but live pages no longer
/// need to infer numbers or NULL from display text during export.
public enum TableRowExporter {
    /// `columnIndexes` limits the export to those snapshot columns, kept in
    /// table order. Nil exports every column; an empty set exports none and throws.
    public static func render(
        snapshot: ExplorerTableSnapshot,
        selectedRows: IndexSet,
        format: TableExportFormat,
        options: TableExportOptions = .init(),
        columnIndexes: IndexSet? = nil
    ) throws -> String {
        let rows = try selectedRowsInBounds(snapshot: snapshot, selectedRows: selectedRows)
        let columns = exportColumns(snapshot: snapshot, options: options, columnIndexes: columnIndexes)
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
    ) throws -> [[ExplorerTableCell]] {
        guard !selectedRows.isEmpty else { throw TableExportError.emptySelection }
        guard !snapshot.columns.isEmpty, snapshot.cells.allSatisfy({ $0.count == snapshot.columns.count }) else {
            throw TableExportError.invalidSnapshot
        }
        let rows = selectedRows.compactMap { index -> [ExplorerTableCell]? in
            guard snapshot.cells.indices.contains(index) else { return nil }
            return snapshot.cells[index]
        }
        guard !rows.isEmpty else { throw TableExportError.emptySelection }
        return rows
    }

    private static func exportColumns(
        snapshot: ExplorerTableSnapshot,
        options: TableExportOptions,
        columnIndexes: IndexSet? = nil
    ) -> [(index: Int, column: ExplorerColumn)] {
        snapshot.columns.enumerated().compactMap { index, column in
            guard columnIndexes?.contains(index) ?? true else { return nil }
            guard options.includeAutoIncrementPrimaryKey || !column.isPrimaryKey else { return nil }
            return (index, column)
        }
    }

    private static func renderJSON(
        columns: [(index: Int, column: ExplorerColumn)],
        rows: [[ExplorerTableCell]]
    ) throws -> String {
        let keys = try columns.map { try jsonFragment($0.column.name) }
        let objects = try rows.map { row -> String in
            let fields = try columns.enumerated().map { position, column in
                "\(keys[position]):\(try jsonFragment(jsonValue(cell: row[column.index], type: column.column.type)))"
            }
            return "{\(fields.joined(separator: ","))}"
        }
        return "[\(objects.joined(separator: ","))]"
    }

    /// Newline-delimited JSON objects for one bounded page. Validation,
    /// primary-key filtering, and column-key encoding happen once per call;
    /// scalar fragments (null/bool/string) skip JSONSerialization entirely.
    /// Output is byte-identical to rendering each row through `render(.json)`
    /// and stripping its enclosing brackets.
    public static func renderJSONLines(
        snapshot: ExplorerTableSnapshot,
        selectedRows: IndexSet,
        options: TableExportOptions = .init()
    ) throws -> String {
        let rows = try selectedRowsInBounds(snapshot: snapshot, selectedRows: selectedRows)
        let columns = exportColumns(snapshot: snapshot, options: options)
        guard !columns.isEmpty else { throw TableExportError.noColumnsAfterPrimaryKeyExclusion }

        let keys = try columns.map { try jsonFragment($0.column.name) }
        var lines: [String] = []
        lines.reserveCapacity(rows.count)
        for row in rows {
            var fields: [String] = []
            fields.reserveCapacity(columns.count)
            for (position, column) in columns.enumerated() {
                let value = try scalarJSONFragment(jsonValue(cell: row[column.index], type: column.column.type))
                fields.append("\(keys[position]):\(value)")
            }
            lines.append("{\(fields.joined(separator: ","))}")
        }
        return lines.joined(separator: "\n") + "\n"
    }

    private static func renderCSV(
        columns: [(index: Int, column: ExplorerColumn)],
        rows: [[ExplorerTableCell]],
        includeHeader: Bool
    ) -> String {
        var lines: [String] = []
        if includeHeader {
            lines.append(columns.map { csvField($0.column.name) }.joined(separator: ","))
        }
        for row in rows {
            lines.append(columns.map { csvField(cell: row[$0.index]) }.joined(separator: ","))
        }
        return lines.joined(separator: "\r\n") + "\r\n"
    }

    static func csvHeader(columns: [ExplorerColumn]) -> String {
        columns.map { csvField($0.name) }.joined(separator: ",") + "\r\n"
    }

    private static func renderInsertSQL(
        table: String,
        columns: [(index: Int, column: ExplorerColumn)],
        rows: [[ExplorerTableCell]]
    ) -> String {
        let columnList = columns.map { quoteIdentifier($0.column.name) }.joined(separator: ", ")
        let values = rows.map { row in
            let fields = columns.map { index, column in
                sqlLiteral(cell: row[index], type: column.type)
            }
            return "(\(fields.joined(separator: ", ")))"
        }.joined(separator: ",\n")
        return "INSERT INTO \(quoteIdentifier(table)) (\(columnList)) VALUES\n\(values);\n"
    }

    private static func csvField(cell: ExplorerTableCell) -> String {
        guard !cell.isNull else { return "" }
        return csvField(cell.displayText)
    }

    private static func csvField(_ value: String) -> String {
        guard value.contains(where: { $0 == "," || $0 == "\"" || $0 == "\n" || $0 == "\r" }) else {
            return value
        }
        return "\"\(value.replacingOccurrences(of: "\"", with: "\"\""))\""
    }

    private static func jsonValue(cell: ExplorerTableCell, type: String) -> Any {
        switch cell {
        case .null:
            return NSNull()
        case let .boolean(value):
            return value
        case let .signedInteger(value):
            return NSNumber(value: value)
        case let .unsignedInteger(value):
            return NSNumber(value: value)
        case let .floatingPoint(value):
            return NSNumber(value: value)
        case let .decimal(value):
            return NSDecimalNumber(string: value)
        case let .json(value, _):
            if let data = value.data(using: .utf8),
               let object = try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed]) {
                return object
            }
            return value
        case let .text(raw, _):
            return jsonValueFromText(raw, type: type)
        case let .date(value), let .dateTime(value), let .time(value):
            return value
        case .bytes:
            return cell.displayText
        }
    }

    private static func jsonValueFromText(_ raw: String, type: String) -> Any {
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

    /// Fast fragment path for the scalar shapes `jsonValue` can produce.
    /// Nulls, booleans, and strings are emitted directly; numbers and nested
    /// containers keep the JSONSerialization byte format. The CFBoolean check
    /// is required because `as? NSNumber` also matches plain numeric values.
    private static func scalarJSONFragment(_ value: Any) throws -> String {
        switch value {
        case is NSNull:
            return "null"
        case let number as NSNumber where CFGetTypeID(number) == CFBooleanGetTypeID():
            return number.boolValue ? "true" : "false"
        case let string as String:
            return jsonStringFragment(string)
        default:
            return try jsonFragment(value)
        }
    }

    private static func jsonStringFragment(_ value: String) -> String {
        var fragment = "\""
        for scalar in value.unicodeScalars {
            switch scalar {
            case "\"": fragment += "\\\""
            case "\\": fragment += "\\\\"
            case "\n": fragment += "\\n"
            case "\r": fragment += "\\r"
            case "\t": fragment += "\\t"
            case "\u{08}": fragment += "\\b"
            case "\u{0C}": fragment += "\\f"
            default:
                if scalar.value < 0x20 {
                    fragment += String(format: "\\u%04x", scalar.value)
                } else {
                    fragment.unicodeScalars.append(scalar)
                }
            }
        }
        fragment += "\""
        return fragment
    }

    private static func sqlLiteral(cell: ExplorerTableCell, type: String) -> String {
        guard !cell.isNull else { return "NULL" }
        switch cell {
        case let .boolean(value): return value ? "1" : "0"
        case let .signedInteger(value): return String(value)
        case let .unsignedInteger(value): return String(value)
        case let .floatingPoint(value): return String(value)
        case let .decimal(value): return value
        case let .bytes(value, _):
            return "X'" + hexString(value) + "'"
        case let .text(raw, _):
            let normalizedType = type.lowercased()
            if isNumericType(normalizedType), NSDecimalNumber(string: raw) != NSDecimalNumber.notANumber {
                return raw
            }
            return quoteStringLiteral(raw)
        case let .date(value), let .dateTime(value), let .time(value), let .json(value, _):
            return quoteStringLiteral(value)
        case .null:
            return "NULL"
        }
    }

    private static let hexDigits = Array("0123456789abcdef".utf8)

    private static func hexString<Bytes: Collection>(_ bytes: Bytes) -> String where Bytes.Element == UInt8 {
        var output = [UInt8]()
        output.reserveCapacity(bytes.count * 2)
        for byte in bytes {
            output.append(hexDigits[Int(byte >> 4)])
            output.append(hexDigits[Int(byte & 0x0F)])
        }
        return String(decoding: output, as: UTF8.self)
    }

    private static func quoteStringLiteral(_ raw: String) -> String {
        let escaped = raw
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "'", with: "''")
        return "'\(escaped)'"
    }

    private static func quoteIdentifier(_ identifier: String) -> String {
        "`\(identifier.replacingOccurrences(of: "`", with: "``"))`"
    }

    private static func isNumericType(_ type: String) -> Bool {
        ["tinyint", "smallint", "mediumint", "int", "integer", "bigint", "decimal", "numeric", "float", "double", "real"].contains {
            type.contains($0)
        }
    }
}
