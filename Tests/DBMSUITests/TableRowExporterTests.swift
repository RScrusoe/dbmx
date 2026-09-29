@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

final class TableRowExporterTests: XCTestCase {
    private let snapshot = ExplorerTableSnapshot(
        table: ExplorerTable(
            database: ExplorerDatabase(profileID: "profile", name: "tenant"),
            name: "user`events"
        ),
        columns: [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true),
            ExplorerColumn(name: "name", type: "VARCHAR(255)", isNullable: false),
            ExplorerColumn(name: "note", type: "TEXT", isNullable: true)
        ],
        rows: [
            ["7", "O'Reilly, Jr.", "NULL"],
            ["8", "line\none", "literal NULL"],
            ["9", "Ada", "quoted \"value\""]
        ],
        offset: 0,
        hasMore: false
    )

    func testJSONUsesColumnOrderTypedNumbersAndNull() throws {
        let output = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet([0, 2]),
            format: .json
        )

        XCTAssertEqual(
            output,
            "[{\"id\":7,\"name\":\"O'Reilly, Jr.\",\"note\":null},{\"id\":9,\"name\":\"Ada\",\"note\":\"quoted \\\"value\\\"\"}]"
        )
    }

    func testNativeTypedCellsAreExportedWithoutDisplayStringInference() throws {
        let typedSnapshot = ExplorerTableSnapshot(
            table: snapshot.table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT UNSIGNED", isNullable: false),
                ExplorerColumn(name: "enabled", type: "TINYINT(1)", isNullable: false),
                ExplorerColumn(name: "payload", type: "JSON", isNullable: true),
                ExplorerColumn(name: "blob", type: "BLOB", isNullable: true)
            ],
            cells: [[
                .unsignedInteger(15_000),
                .boolean(true),
                .json("{\"kind\":\"event\"}", truncated: false),
                .bytes(Data([0, 255]), truncated: false)
            ]],
            offset: 0,
            hasMore: false
        )

        let output = try TableRowExporter.render(
            snapshot: typedSnapshot,
            selectedRows: IndexSet(integer: 0),
            format: .json
        )

        XCTAssertEqual(output, "[{\"id\":15000,\"enabled\":true,\"payload\":{\"kind\":\"event\"},\"blob\":\"0x00ff\"}]")
    }

    func testCSVIncludesHeaderEscapesFieldsAndLeavesNullEmpty() throws {
        let output = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet([0, 1]),
            format: .csv
        )

        XCTAssertEqual(
            output,
            "id,name,note\r\n7,\"O'Reilly, Jr.\",\r\n8,\"line\none\",literal NULL\r\n"
        )
    }

    func testInsertSQLEscapesIdentifiersValuesAndCanOmitPrimaryKey() throws {
        let withPrimaryKey = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet([0, 2]),
            format: .insertSQL
        )
        XCTAssertEqual(
            withPrimaryKey,
            "INSERT INTO `user``events` (`id`, `name`, `note`) VALUES\n(7, 'O''Reilly, Jr.', NULL),\n(9, 'Ada', 'quoted \"value\"');\n"
        )

        let withoutPrimaryKey = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet([0]),
            format: .insertSQL,
            options: TableExportOptions(includeAutoIncrementPrimaryKey: false)
        )
        XCTAssertEqual(
            withoutPrimaryKey,
            "INSERT INTO `user``events` (`name`, `note`) VALUES\n('O''Reilly, Jr.', NULL);\n"
        )
    }

    private func bytesSnapshot(_ data: Data, truncated: Bool = false) -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "t"),
            columns: [ExplorerColumn(name: "b", type: "BLOB", isNullable: true)],
            cells: [[.bytes(data, truncated: truncated)]],
            offset: 0,
            hasMore: false
        )
    }

    private func insertSQL(data: Data, truncated: Bool = false) throws -> String {
        try TableRowExporter.render(
            snapshot: bytesSnapshot(data, truncated: truncated),
            selectedRows: IndexSet(integer: 0),
            format: .insertSQL
        )
    }

    func testInsertSQLHexEncodingMatchesLowercaseFormat() throws {
        let cases: [(Data, String)] = [
            (Data(), "X''"),
            (Data([0x00]), "X'00'"),
            (Data([0xFF]), "X'ff'"),
            (Data([0x00, 0xFF, 0x10]), "X'00ff10'"),
            (Data([0xDE, 0xAD, 0xBE, 0xEF]), "X'deadbeef'"),
            // Single high nibble pins the `>> 4` / `& 0x0F` digit split.
            (Data([0xAB]), "X'ab'"),
        ]
        for (data, hex) in cases {
            XCTAssertEqual(
                try insertSQL(data: data),
                "INSERT INTO `t` (`b`) VALUES\n(\(hex));\n",
                "mismatch for bytes: \(data.map { String(format: "%02x", $0) }.joined())"
            )
        }
    }

    func testInsertSQLHexEncodingCoversEveryByteValue() throws {
        let allBytes = Data(0...255)
        let expectedHex = (0...255).map { String(format: "%02x", $0) }.joined()
        XCTAssertEqual(expectedHex.count, 512)
        XCTAssertEqual(expectedHex, expectedHex.lowercased())

        XCTAssertEqual(
            try insertSQL(data: allBytes),
            "INSERT INTO `t` (`b`) VALUES\n(X'\(expectedHex)');\n"
        )
    }

    func testInsertSQLTruncatedBytesRenderRetainedPrefix() throws {
        XCTAssertEqual(
            try insertSQL(data: Data([0xDE, 0xAD]), truncated: true),
            "INSERT INTO `t` (`b`) VALUES\n(X'dead');\n"
        )
    }

    func testJSONBytesRenderingIsUnchanged() throws {
        let snapshot = ExplorerTableSnapshot(
            table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "t"),
            columns: [ExplorerColumn(name: "b", type: "BLOB", isNullable: true)],
            cells: [[.bytes(Data([0xDE, 0xAD, 0xBE, 0xEF]), truncated: false)]],
            offset: 0,
            hasMore: false
        )
        XCTAssertEqual(
            try TableRowExporter.render(snapshot: snapshot, selectedRows: IndexSet(integer: 0), format: .json),
            "[{\"b\":\"0xdeadbeef\"}]"
        )
    }

    private func csvSnapshot(cells: [[ExplorerTableCell]]) -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "t"),
            columns: [ExplorerColumn(name: "note", type: "TEXT", isNullable: true)],
            cells: cells,
            offset: 0,
            hasMore: false
        )
    }

    func testCSVQuotesAndDoublesSpecialCharacters() throws {
        let cases: [(ExplorerTableCell, String)] = [
            (.text("a\"b", truncated: false), "\"a\"\"b\""),
            (.text("a,b", truncated: false), "\"a,b\""),
            (.text("a\rb", truncated: false), "\"a\rb\""),
            (.text("a\nb", truncated: false), "\"a\nb\""),
            (.text("a,\"b\r\nc", truncated: false), "\"a,\"\"b\r\nc\""),
            (.null, ""),
            (.text("", truncated: false), ""),
            (.text("plain", truncated: false), "plain"),
            (.text("\"", truncated: false), "\"\"\"\""),
        ]
        for (cell, field) in cases {
            XCTAssertEqual(
                try TableRowExporter.render(
                    snapshot: csvSnapshot(cells: [[cell]]),
                    selectedRows: IndexSet(integer: 0),
                    format: .csv
                ),
                "note\r\n\(field)\r\n",
                "mismatch for cell: \(cell)"
            )
        }
    }

    func testEmptyOrOutOfBoundsSelectionIsRejected() {
        XCTAssertThrowsError(try TableRowExporter.render(snapshot: snapshot, selectedRows: [], format: .json)) { error in
            XCTAssertEqual(error as? TableExportError, .emptySelection)
        }
        XCTAssertThrowsError(try TableRowExporter.render(snapshot: snapshot, selectedRows: IndexSet(integer: 99), format: .json)) { error in
            XCTAssertEqual(error as? TableExportError, .emptySelection)
        }
    }
}
