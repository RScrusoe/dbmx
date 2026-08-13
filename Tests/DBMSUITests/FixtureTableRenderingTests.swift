@testable import DBMSUI
import AppKit
import DBMSFFI
import XCTest

@MainActor
final class TableGridRenderingTests: XCTestCase {
    func testAppKitTableRendersBoundedDynamicRowsAndColumns() {
        let grid = TableGridSnapshot.sample
        let coordinator = TableGridView.Coordinator(snapshot: grid)
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        tableView.delegate = coordinator
        coordinator.installColumns(on: tableView)

        XCTAssertEqual(tableView.numberOfColumns, grid.columns.count)
        XCTAssertEqual(tableView.numberOfRows, grid.rows.count)
        XCTAssertEqual(tableView.tableColumns[0].title, "Tenant")

        let cell = coordinator.tableView(tableView, viewFor: tableView.tableColumns[0], row: 0)
            as? NSTableCellView
        XCTAssertEqual(cell?.textField?.stringValue, "acme")
    }

    func testGridRebuildsColumnsForDifferentTableSnapshot() {
        let coordinator = TableGridView.Coordinator(snapshot: .sample)
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        tableView.delegate = coordinator
        coordinator.installColumns(on: tableView)
        let replacement = TableGridSnapshot(
            columns: [ExplorerColumn(name: "email", type: "VARCHAR", isNullable: true)],
            rows: [["person@example.test"]]
        )

        coordinator.update(snapshot: replacement, tableView: tableView)

        XCTAssertEqual(tableView.numberOfColumns, 1)
        XCTAssertEqual(tableView.tableColumns[0].title, "email")
        XCTAssertEqual(tableView.numberOfRows, 1)
    }
}
