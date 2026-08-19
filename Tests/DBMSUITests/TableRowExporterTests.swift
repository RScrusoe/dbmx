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

    func testEmptyOrOutOfBoundsSelectionIsRejected() {
        XCTAssertThrowsError(try TableRowExporter.render(snapshot: snapshot, selectedRows: [], format: .json)) { error in
            XCTAssertEqual(error as? TableExportError, .emptySelection)
        }
        XCTAssertThrowsError(try TableRowExporter.render(snapshot: snapshot, selectedRows: IndexSet(integer: 99), format: .json)) { error in
            XCTAssertEqual(error as? TableExportError, .emptySelection)
        }
    }
}
