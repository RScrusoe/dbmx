@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// ⌘C follows the same column scope as the export menus: header and rows both
/// narrow to the picked columns, and no pick keeps the full-row copy.
final class TableGridClipboardColumnScopeTests: XCTestCase {
    private let snapshot = TableGridSnapshot(
        columns: [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false),
            ExplorerColumn(name: "name", type: "VARCHAR(255)", isNullable: false),
            ExplorerColumn(name: "note", type: "TEXT", isNullable: true)
        ],
        rows: [
            ["7", "Ada", "first"],
            ["8", "Grace", "second"]
        ]
    )

    func testNilColumnScopeCopiesEveryColumnAsBefore() {
        XCTAssertEqual(
            TableGridClipboard.csv(snapshot: snapshot, selectedRows: IndexSet([0, 1]), columnIndexes: nil),
            TableGridClipboard.csv(snapshot: snapshot, selectedRows: IndexSet([0, 1]))
        )
    }

    func testCopyHeaderAndRowsUseOnlyTheScopedColumns() {
        XCTAssertEqual(
            TableGridClipboard.csv(snapshot: snapshot, selectedRows: IndexSet([0, 1]), columnIndexes: IndexSet([0, 2])),
            "id,note\r\n7,first\r\n8,second\r\n"
        )
    }

    func testSingleColumnCopyOfSelectedRowsOnly() {
        XCTAssertEqual(
            TableGridClipboard.csv(snapshot: snapshot, selectedRows: IndexSet(integer: 1), columnIndexes: IndexSet(integer: 1)),
            "name\r\nGrace\r\n"
        )
    }

    func testEmptyColumnScopeCopiesNothing() {
        XCTAssertEqual(
            TableGridClipboard.csv(snapshot: snapshot, selectedRows: IndexSet([0, 1]), columnIndexes: IndexSet()),
            ""
        )
    }
}
