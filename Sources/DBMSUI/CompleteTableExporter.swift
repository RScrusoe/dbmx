import DBMSFFI
import Foundation

/// File formats for exporting every row in a table. Unlike `TableExportFormat`,
/// these exports are paginated and never use the clipboard.
public enum CompleteTableExportFormat: String, CaseIterable, Sendable, Equatable, Identifiable {
    case csv
    case json
    case jsonLines
    case sql

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .csv: "CSV"
        case .json: "JSON"
        case .jsonLines: "JSON Lines"
        case .sql: "SQL INSERTs"
        }
    }

    public var fileExtension: String {
        switch self {
        case .csv: "csv"
        case .json: "json"
        case .jsonLines: "jsonl"
        case .sql: "sql"
        }
    }

    public var contentTypeIdentifier: String {
        switch self {
        case .csv: "public.comma-separated-values-text"
        case .json, .jsonLines: "public.json"
        case .sql: "public.source-code"
        }
    }
}

public enum CompleteTableExportError: LocalizedError, Sendable, Equatable {
    case invalidPage
    case inconsistentColumns
    case emptyPageWithMoreRows

    public var errorDescription: String? {
        switch self {
        case .invalidPage:
            "The database returned an invalid table page for export."
        case .inconsistentColumns:
            "The table columns changed while the export was running."
        case .emptyPageWithMoreRows:
            "The database returned an empty page while reporting more rows."
        }
    }
}

/// Streams a complete table to a temporary file using bounded browse pages.
/// The final destination is replaced only after every page has been written,
/// so cancellation or a failed read cannot leave a misleading partial export.
public enum CompleteTableExporter {
    public typealias PageLoader = @Sendable (ExplorerTableBrowseRequest) async throws -> ExplorerTableSnapshot

    public static let pageSize: ExplorerBrowsePageSize = .twoHundred
    public static let largeTableWarningThreshold: UInt64 = 10_000

    public static func export(
        table: ExplorerTable,
        format: CompleteTableExportFormat,
        destination: URL,
        loadPage: @escaping PageLoader,
        progress: @escaping @Sendable (Int) -> Void = { _ in }
    ) async throws -> Int {
        let fileManager = FileManager.default
        let temporaryURL = destination
            .deletingLastPathComponent()
            .appendingPathComponent(".\(destination.lastPathComponent).\(UUID().uuidString).partial")

        guard fileManager.createFile(atPath: temporaryURL.path, contents: nil) else {
            throw CocoaError(.fileWriteUnknown, userInfo: [NSFilePathErrorKey: temporaryURL.path])
        }

        do {
            let writer = try TextFileWriter(url: temporaryURL)
            do {
                let count = try await writeExport(
                    table: table,
                    format: format,
                    writer: writer,
                    loadPage: loadPage,
                    progress: progress
                )
                try await writer.close()
                if fileManager.fileExists(atPath: destination.path) {
                    _ = try fileManager.replaceItemAt(destination, withItemAt: temporaryURL)
                } else {
                    try fileManager.moveItem(at: temporaryURL, to: destination)
                }
                return count
            } catch {
                try? await writer.close()
                throw error
            }
        } catch {
            try? fileManager.removeItem(at: temporaryURL)
            throw error
        }
    }

    private static func writeExport(
        table: ExplorerTable,
        format: CompleteTableExportFormat,
        writer: TextFileWriter,
        loadPage: @escaping PageLoader,
        progress: @escaping @Sendable (Int) -> Void
    ) async throws -> Int {
        var page = try await loadPage(ExplorerTableBrowseRequest(pageSize: pageSize))
        guard page.table == table, !page.columns.isEmpty else { throw CompleteTableExportError.invalidPage }

        let columns = page.columns
        var offset = 0
        var totalRows = 0
        var wroteRows = false

        if format == .json {
            try await writer.write("[")
        } else if format == .csv, page.cells.isEmpty {
            try await writer.write(TableRowExporter.csvHeader(columns: columns))
        }

        while true {
            try Task.checkCancellation()
            guard page.table == table else { throw CompleteTableExportError.invalidPage }
            guard page.columns == columns else { throw CompleteTableExportError.inconsistentColumns }
            if page.cells.isEmpty {
                if page.hasMore { throw CompleteTableExportError.emptyPageWithMoreRows }
                break
            }

            let selectedRows = IndexSet(integersIn: 0..<page.cells.count)
            switch format {
            case .csv:
                let content = try TableRowExporter.render(
                    snapshot: page,
                    selectedRows: selectedRows,
                    format: .csv,
                    options: TableExportOptions(includeColumnHeaders: !wroteRows)
                )
                try await writer.write(content)
            case .json:
                let content = try TableRowExporter.render(
                    snapshot: page,
                    selectedRows: selectedRows,
                    format: .json
                )
                let objects = String(content.dropFirst().dropLast())
                if !objects.isEmpty {
                    if wroteRows { try await writer.write(",") }
                    try await writer.write(objects)
                }
            case .jsonLines:
                let lines = try page.cells.indices.map { index in
                    let content = try TableRowExporter.render(
                        snapshot: page,
                        selectedRows: IndexSet(integer: index),
                        format: .json
                    )
                    return String(content.dropFirst().dropLast())
                }.joined(separator: "\n") + "\n"
                try await writer.write(lines)
            case .sql:
                let content = try TableRowExporter.render(
                    snapshot: page,
                    selectedRows: selectedRows,
                    format: .insertSQL
                )
                try await writer.write(content)
            }

            wroteRows = true
            totalRows += page.cells.count
            progress(totalRows)
            guard page.hasMore else { break }
            offset += page.cells.count
            page = try await loadPage(ExplorerTableBrowseRequest(offset: offset, pageSize: pageSize))
        }

        if format == .json {
            try await writer.write("]")
        }
        return totalRows
    }
}

private actor TextFileWriter {
    private let handle: FileHandle

    init(url: URL) throws {
        handle = try FileHandle(forWritingTo: url)
    }

    func write(_ text: String) throws {
        try handle.write(contentsOf: Data(text.utf8))
    }

    func close() throws {
        try handle.close()
    }
}
