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
        XCTAssertEqual(tableView.columnAutoresizingStyle, .noColumnAutoresizing)
        XCTAssertEqual(tableView.tableColumns.map(\.width), [140, 140, 140])
        XCTAssertEqual(tableView.tableColumns.map(\.minWidth), [80, 80, 80])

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

    func testNativeSelectionChangeForwardsSelectedRows() async {
        var selected = IndexSet()
        let coordinator = TableGridView.Coordinator(
            snapshot: .sample,
            onSelectionChange: { selected = $0 }
        )
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        tableView.allowsMultipleSelection = true
        coordinator.installColumns(on: tableView)
        tableView.reloadData()

        // Select without AppKit's automatic delegate notification so this
        // test exercises the coordinator callback deterministically.
        tableView.selectRowIndexes(IndexSet([0, 1]), byExtendingSelection: false)
        tableView.delegate = coordinator
        coordinator.tableViewSelectionDidChange(Notification(name: NSTableView.selectionDidChangeNotification, object: tableView))
        try? await Task.sleep(for: .milliseconds(10))

        XCTAssertEqual(selected, IndexSet([0, 1]))
    }

    func testSelectionSurvivesUpdateWithUnchangedSnapshot() {
        let coordinator = TableGridView.Coordinator(snapshot: .sample, selectedRows: IndexSet(integer: 0))
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        tableView.delegate = coordinator
        tableView.allowsMultipleSelection = true
        coordinator.installColumns(on: tableView)
        tableView.reloadData()

        tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        coordinator.update(snapshot: .sample, selectedRows: IndexSet(integer: 0), tableView: tableView)

        XCTAssertEqual(tableView.selectedRowIndexes, IndexSet(integer: 0))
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

    func testNativeCopyDefaultsToCSVWithColumnHeaders() {
        let output = TableGridClipboard.csv(
            snapshot: .sample,
            selectedRows: IndexSet([0, 2])
        )

        XCTAssertEqual(
            output,
            "Tenant,Table,Rows\r\nacme,users,128\r\ninitech,events,256\r\n"
        )
    }

    func testNativeCopyCSVQuotesValuesAndLeavesNullEmpty() {
        let snapshot = TableGridSnapshot(
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false),
                ExplorerColumn(name: "note", type: "TEXT", isNullable: true)
            ],
            rows: [["7", "hello, \"world\""], ["8", "NULL"]]
        )

        XCTAssertEqual(
            TableGridClipboard.csv(snapshot: snapshot, selectedRows: IndexSet([0, 1])),
            "id,note\r\n7,\"hello, \"\"world\"\"\"\r\n8,\r\n"
        )
    }
}
