@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// Column scope narrows selection exports to the picked columns. Rows are
/// still chosen separately, so these tests vary only the column dimension.
final class TableRowExporterColumnScopeTests: XCTestCase {
    private let snapshot = ExplorerTableSnapshot(
        table: ExplorerTable(
            database: ExplorerDatabase(profileID: "profile", name: "tenant"),
            name: "users"
        ),
        columns: [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true),
            ExplorerColumn(name: "name", type: "VARCHAR(255)", isNullable: false),
            ExplorerColumn(name: "note", type: "TEXT", isNullable: true)
        ],
        rows: [
            ["7", "Ada", "first"],
            ["8", "Grace", "second"]
        ],
        offset: 0,
        hasMore: false
    )

    func testNilColumnScopeIsByteIdenticalToTheUnscopedExport() throws {
        let unscoped = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet([0, 1]),
            format: .csv
        )
        let nilScoped = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet([0, 1]),
            format: .csv,
            columnIndexes: nil
        )

        XCTAssertEqual(nilScoped, unscoped)
        XCTAssertEqual(nilScoped, "id,name,note\r\n7,Ada,first\r\n8,Grace,second\r\n")
    }

    func testJSONKeepsOnlyScopedColumnsInTableOrder() throws {
        let output = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet([0, 1]),
            format: .json,
            columnIndexes: IndexSet([2, 0])
        )

        XCTAssertEqual(output, "[{\"id\":7,\"note\":\"first\"},{\"id\":8,\"note\":\"second\"}]")
    }

    func testCSVHeaderAndRowsUseOnlyTheScopedColumn() throws {
        let output = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet([0, 1]),
            format: .csv,
            columnIndexes: IndexSet(integer: 1)
        )

        XCTAssertEqual(output, "name\r\nAda\r\nGrace\r\n")
    }

    func testInsertSQLListsOnlyTheScopedColumns() throws {
        let output = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet([0, 1]),
            format: .insertSQL,
            columnIndexes: IndexSet([0, 1])
        )

        XCTAssertEqual(
            output,
            "INSERT INTO `users` (`id`, `name`) VALUES\n(7, 'Ada'),\n(8, 'Grace');\n"
        )
    }

    func testColumnScopeCombinesWithOmitPrimaryKeyRule() throws {
        let output = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet([0, 1]),
            format: .insertSQL,
            options: TableExportOptions(includeAutoIncrementPrimaryKey: false),
            columnIndexes: IndexSet([0, 1])
        )

        XCTAssertEqual(output, "INSERT INTO `users` (`name`) VALUES\n('Ada'),\n('Grace');\n")
    }

    func testScopingOnlyThePrimaryKeyWhileOmittingItIsRejected() {
        XCTAssertThrowsError(
            try TableRowExporter.render(
                snapshot: snapshot,
                selectedRows: IndexSet(integer: 0),
                format: .json,
                options: TableExportOptions(includeAutoIncrementPrimaryKey: false),
                columnIndexes: IndexSet(integer: 0)
            )
        ) { error in
            XCTAssertEqual(error as? TableExportError, .noColumnsAfterPrimaryKeyExclusion)
        }
    }

    /// An empty set is an explicit "no columns", not a fallback to every column.
    /// Callers that mean "all columns" must pass nil.
    func testEmptyColumnScopeIsRejectedInsteadOfExportingEverything() {
        XCTAssertThrowsError(
            try TableRowExporter.render(
                snapshot: snapshot,
                selectedRows: IndexSet(integer: 0),
                format: .csv,
                columnIndexes: IndexSet()
            )
        ) { error in
            XCTAssertEqual(error as? TableExportError, .noColumnsAfterPrimaryKeyExclusion)
        }
    }

    func testColumnIndexesOutsideTheSnapshotAreIgnored() throws {
        let output = try TableRowExporter.render(
            snapshot: snapshot,
            selectedRows: IndexSet(integer: 1),
            format: .csv,
            columnIndexes: IndexSet([1, 42])
        )

        XCTAssertEqual(output, "name\r\nGrace\r\n")
    }
}
