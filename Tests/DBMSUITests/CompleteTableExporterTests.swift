@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

final class CompleteTableExporterTests: XCTestCase {
    private let table = ExplorerTable(
        database: ExplorerDatabase(profileID: "profile", name: "tenant"),
        name: "events"
    )

    private var columns: [ExplorerColumn] {
        [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false),
            ExplorerColumn(name: "name", type: "VARCHAR(255)", isNullable: true)
        ]
    }

    /// Pages keyed by the primary-key cursor the previous page handed back,
    /// standing in for a table that has a primary key.
    private func cursorPages(
        firstRows: [[ExplorerTableCell]],
        secondRows: [[ExplorerTableCell]],
        table: ExplorerTable,
        columns: [ExplorerColumn]
    ) -> @Sendable (ExplorerTableExportRequest) async throws -> ExplorerTableExportPage {
        let firstCursor = [ExplorerPrimaryKeyValue(column: "id", value: "2")]
        return { request in
            if request.afterPrimaryKey == nil {
                return ExplorerTableExportPage(
                    table: table,
                    columns: columns,
                    cells: firstRows,
                    hasMore: true,
                    nextPrimaryKey: firstCursor
                )
            }
            XCTAssertEqual(request.afterPrimaryKey, firstCursor)
            XCTAssertEqual(request.offset, 0, "keyset paging must not advance a row offset")
            return ExplorerTableExportPage(
                table: table,
                columns: columns,
                cells: secondRows,
                hasMore: false,
                nextPrimaryKey: nil
            )
        }
    }

    func testCompleteExportsReadEveryPageWithoutUsingClipboard() async throws {
        let firstRows: [[ExplorerTableCell]] = [
            [.signedInteger(1), .text("Ada", truncated: false)],
            [.signedInteger(2), .text("Grace", truncated: false)]
        ]
        let secondRows: [[ExplorerTableCell]] = [
            [.signedInteger(3), .null]
        ]
        let loadPage = cursorPages(
            firstRows: firstRows,
            secondRows: secondRows,
            table: table,
            columns: columns
        )

        for format in CompleteTableExportFormat.allCases {
            let destination = FileManager.default.temporaryDirectory
                .appendingPathComponent("mydbms-export-\(format.fileExtension)-\(UUID().uuidString)")
            defer { try? FileManager.default.removeItem(at: destination) }

            let count = try await CompleteTableExporter.export(
                table: table,
                format: format,
                destination: destination,
                loadPage: loadPage
            )

            XCTAssertEqual(count, 3)
            let output = try String(contentsOf: destination, encoding: .utf8)
            switch format {
            case .csv:
                XCTAssertEqual(output, "id,name\r\n1,Ada\r\n2,Grace\r\n3,\r\n")
            case .json:
                XCTAssertEqual(output, "[{\"id\":1,\"name\":\"Ada\"},{\"id\":2,\"name\":\"Grace\"},{\"id\":3,\"name\":null}]")
            case .jsonLines:
                XCTAssertEqual(output, "{\"id\":1,\"name\":\"Ada\"}\n{\"id\":2,\"name\":\"Grace\"}\n{\"id\":3,\"name\":null}\n")
            case .sql:
                XCTAssertEqual(
                    output,
                    "INSERT INTO `events` (`id`, `name`) VALUES\n(1, 'Ada'),\n(2, 'Grace');\nINSERT INTO `events` (`id`, `name`) VALUES\n(3, NULL);\n"
                )
            }
        }
    }

    /// A table with no primary key reports no cursor, and the export must then
    /// fall back to counting rows rather than refusing to run.
    func testTablesWithoutAPrimaryKeyFallBackToRowCountPaging() async throws {
        let destination = FileManager.default.temporaryDirectory
            .appendingPathComponent("mydbms-keyless-export-\(UUID().uuidString).csv")
        defer { try? FileManager.default.removeItem(at: destination) }
        let table = self.table
        let columns = self.columns
        let offsetsSeen = OffsetBox()

        let count = try await CompleteTableExporter.export(
            table: table,
            format: .csv,
            destination: destination,
            loadPage: { request in
                await offsetsSeen.append(request.offset)
                XCTAssertNil(request.afterPrimaryKey)
                if request.offset == 0 {
                    return ExplorerTableExportPage(
                        table: table,
                        columns: columns,
                        cells: [[.signedInteger(1), .text("Ada", truncated: false)]],
                        hasMore: true,
                        nextPrimaryKey: nil
                    )
                }
                return ExplorerTableExportPage(
                    table: table,
                    columns: columns,
                    cells: [[.signedInteger(2), .text("Grace", truncated: false)]],
                    hasMore: false,
                    nextPrimaryKey: nil
                )
            }
        )

        XCTAssertEqual(count, 2)
        let recordedOffsets = await offsetsSeen.values()
        XCTAssertEqual(recordedOffsets, [0, 1])
        XCTAssertEqual(
            try String(contentsOf: destination, encoding: .utf8),
            "id,name\r\n1,Ada\r\n2,Grace\r\n"
        )
    }

    /// Every page must arrive with whole values. A value that arrived as a
    /// bounded preview would already be shortened before the file is written.
    func testExportedValuesAreWholeRatherThanBoundedPreviews() async throws {
        let destination = FileManager.default.temporaryDirectory
            .appendingPathComponent("mydbms-long-export-\(UUID().uuidString).json")
        defer { try? FileManager.default.removeItem(at: destination) }
        let table = self.table
        let longValue = String(repeating: "x", count: 4_096)
        let columns = [ExplorerColumn(name: "payload", type: "LONGTEXT", isNullable: true)]

        let count = try await CompleteTableExporter.export(
            table: table,
            format: .json,
            destination: destination,
            loadPage: { _ in
                ExplorerTableExportPage(
                    table: table,
                    columns: columns,
                    // Not flagged truncated: the export path never bounds values.
                    cells: [[.text(longValue, truncated: false)]],
                    hasMore: false,
                    nextPrimaryKey: nil
                )
            }
        )

        XCTAssertEqual(count, 1)
        let output = try String(contentsOf: destination, encoding: .utf8)
        XCTAssertEqual(output, "[{\"payload\":\"\(longValue)\"}]")
    }

    func testEmptyCSVStillWritesColumnHeaders() async throws {
        let destination = FileManager.default.temporaryDirectory
            .appendingPathComponent("mydbms-empty-export-\(UUID().uuidString).csv")
        defer { try? FileManager.default.removeItem(at: destination) }
        let table = self.table
        let columns = self.columns

        let count = try await CompleteTableExporter.export(
            table: table,
            format: .csv,
            destination: destination,
            loadPage: { _ in
                ExplorerTableExportPage(
                    table: table,
                    columns: columns,
                    cells: [],
                    hasMore: false,
                    nextPrimaryKey: nil
                )
            }
        )

        XCTAssertEqual(count, 0)
        XCTAssertEqual(try String(contentsOf: destination, encoding: .utf8), "id,name\r\n")
    }

    /// A schema change mid-export must fail loudly rather than write a file
    /// whose later rows no longer match its header.
    func testColumnChangesMidExportAreRejected() async throws {
        let destination = FileManager.default.temporaryDirectory
            .appendingPathComponent("mydbms-schema-change-\(UUID().uuidString).csv")
        defer { try? FileManager.default.removeItem(at: destination) }
        let table = self.table
        let columns = self.columns

        do {
            _ = try await CompleteTableExporter.export(
                table: table,
                format: .csv,
                destination: destination,
                loadPage: { request in
                    if request.afterPrimaryKey == nil {
                        return ExplorerTableExportPage(
                            table: table,
                            columns: columns,
                            cells: [[.signedInteger(1), .text("Ada", truncated: false)]],
                            hasMore: true,
                            nextPrimaryKey: [ExplorerPrimaryKeyValue(column: "id", value: "1")]
                        )
                    }
                    return ExplorerTableExportPage(
                        table: table,
                        columns: columns + [ExplorerColumn(name: "extra", type: "INT", isNullable: true)],
                        cells: [[.signedInteger(2), .text("Grace", truncated: false), .signedInteger(9)]],
                        hasMore: false,
                        nextPrimaryKey: nil
                    )
                }
            )
            XCTFail("expected the schema change to fail the export")
        } catch let error as CompleteTableExportError {
            XCTAssertEqual(error, .inconsistentColumns)
        }
        // The partial file is removed; nothing misleading is left behind.
        XCTAssertFalse(FileManager.default.fileExists(atPath: destination.path))
    }

    func testEmptyPageThatClaimsMoreRowsIsRejected() async throws {
        let destination = FileManager.default.temporaryDirectory
            .appendingPathComponent("mydbms-empty-more-\(UUID().uuidString).csv")
        defer { try? FileManager.default.removeItem(at: destination) }
        let table = self.table
        let columns = self.columns

        do {
            _ = try await CompleteTableExporter.export(
                table: table,
                format: .csv,
                destination: destination,
                loadPage: { _ in
                    ExplorerTableExportPage(
                        table: table,
                        columns: columns,
                        cells: [],
                        hasMore: true,
                        nextPrimaryKey: [ExplorerPrimaryKeyValue(column: "id", value: "1")]
                    )
                }
            )
            XCTFail("expected an empty page reporting more rows to fail the export")
        } catch let error as CompleteTableExportError {
            XCTAssertEqual(error, .emptyPageWithMoreRows)
        }
    }
}

/// Collects the offsets a page loader is asked for, across the await points of
/// an async closure.
private actor OffsetBox {
    private(set) var recorded: [Int] = []

    func append(_ offset: Int) {
        recorded.append(offset)
    }

    func values() -> [Int] {
        recorded
    }
}
