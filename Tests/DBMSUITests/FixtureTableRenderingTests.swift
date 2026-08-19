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
        tableView.allowsMultipleSelection = true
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
        tableView.allowsMultipleSelection = true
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

    func testClickingNativeHeaderForwardsColumnName() {
        var clickedColumn: String?
        let coordinator = TableGridView.Coordinator(snapshot: .sample) { clickedColumn = $0 }
        let tableView = NSTableView()
        tableView.delegate = coordinator
        coordinator.installColumns(on: tableView)

        coordinator.tableView(tableView, didClick: tableView.tableColumns[1])

        XCTAssertEqual(clickedColumn, "Table")
    }

    func testNativeSelectionChangeForwardsSelectedRows() {
        var selected = IndexSet()
        let coordinator = TableGridView.Coordinator(
            snapshot: .sample,
            onSelectionChange: { selected = $0 }
        )
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        tableView.delegate = coordinator
        tableView.allowsMultipleSelection = true
        coordinator.installColumns(on: tableView)
        tableView.reloadData()

        tableView.selectRowIndexes(IndexSet([0, 1]), byExtendingSelection: false)
        coordinator.tableViewSelectionDidChange(Notification(name: NSTableView.selectionDidChangeNotification, object: tableView))

        XCTAssertEqual(selected, IndexSet([0, 1]))
    }

    func testRightClickOnUnselectedRowReplacesSelectionBeforeExportMenu() {
        var menuSelection = IndexSet()
        let coordinator = TableGridView.Coordinator(
            snapshot: .sample,
            onContextMenu: { rows in
                menuSelection = rows
                return NSMenu()
            }
        )
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        tableView.delegate = coordinator
        tableView.allowsMultipleSelection = true
        coordinator.installColumns(on: tableView)
        tableView.reloadData()
        tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)

        _ = coordinator.tableView(
            tableView,
            menuForRows: IndexSet(integer: 1),
            withColumns: IndexSet([0, 1, 2])
        )

        XCTAssertEqual(menuSelection, IndexSet(integer: 1))
    }
}
