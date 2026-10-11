@testable import DBMSUI
import AppKit
import DBMSFFI
import XCTest

@MainActor
final class TableGridRenderingTests: XCTestCase {
    func testReadOnlyCellDoubleClickRoutesThroughGridToInspectorCallback() throws {
        let snapshot = TableGridSnapshot(
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            rows: [["Ada"]]
        )
        var inspectedCell: (Int, Int)?
        let coordinator = TableGridView.Coordinator(
            snapshot: snapshot,
            onCellDoubleClick: { row, column in inspectedCell = (row, column) }
        )
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        coordinator.installColumns(on: tableView)
        let cell = try XCTUnwrap(
            coordinator.tableView(tableView, viewFor: tableView.tableColumns[0], row: 0)
                as? TableGridCellView
        )
        cell.frame = NSRect(x: 0, y: 0, width: 120, height: 24)
        let event = try XCTUnwrap(NSEvent.mouseEvent(
            with: .leftMouseDown,
            location: .zero,
            modifierFlags: [],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            eventNumber: 1,
            clickCount: 2,
            pressure: 1
        ))

        XCTAssertTrue(cell.hitTest(NSPoint(x: 1, y: 1)) === cell)
        cell.mouseDown(with: event)

        XCTAssertEqual(inspectedCell?.0, 0)
        XCTAssertEqual(inspectedCell?.1, 0)
        XCTAssertFalse(cell.gridTextField.isSelectable)
    }

    func testInitialColumnWidthsAreContentAwareAndBounded() {
        let coordinator = TableGridView.Coordinator(snapshot: .sample, widthStore: GridColumnWidthStore())
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        coordinator.installColumns(on: tableView)

        let widths = tableView.tableColumns.map(\.width)
        XCTAssertEqual(widths.count, 3)
        for width in widths {
            XCTAssertGreaterThanOrEqual(width, GridColumnWidthEstimator.minimumWidth)
            XCTAssertLessThanOrEqual(width, GridColumnWidthEstimator.defaultMaximumWidth)
        }
        XCTAssertEqual(tableView.tableColumns.map(\.minWidth), [60, 60, 60])
    }

    func testViewportCollapseAndExpansionDoNotCompressColumnWidths() {
        let coordinator = TableGridView.Coordinator(snapshot: .sample, widthStore: GridColumnWidthStore())
        let tableView = NSTableView(frame: NSRect(x: 0, y: 0, width: 900, height: 240))
        tableView.dataSource = coordinator
        coordinator.installColumns(on: tableView)
        let installed = tableView.tableColumns.map(\.width)

        tableView.setFrameSize(NSSize(width: 300, height: 240))
        tableView.setFrameSize(NSSize(width: 900, height: 240))

        XCTAssertEqual(tableView.columnAutoresizingStyle, .noColumnAutoresizing)
        XCTAssertEqual(tableView.tableColumns.map(\.width), installed)
    }

    func testUnchangedSnapshotUpdatePreservesUserColumnWidths() {
        let coordinator = TableGridView.Coordinator(snapshot: .sample)
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        coordinator.installColumns(on: tableView)
        tableView.tableColumns[0].width = 260
        tableView.tableColumns[1].width = 145
        tableView.tableColumns[2].width = 220

        coordinator.update(snapshot: .sample, selectedRows: IndexSet(integer: 0), tableView: tableView)

        XCTAssertEqual(tableView.tableColumns.map(\.width), [260, 145, 220])
    }

    func testTableMouseDoubleClickRoutesToInspectorCallback() throws {
        let snapshot = TableGridSnapshot(
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            rows: [["Ada"]]
        )
        var inspectedCell: (Int, Int)?
        let coordinator = TableGridView.Coordinator(
            snapshot: snapshot,
            onCellDoubleClick: { row, column in inspectedCell = (row, column) }
        )
        let tableView = CopyingTableView(frame: NSRect(x: 0, y: 0, width: 120, height: 24))
        tableView.headerView = nil
        tableView.rowHeight = 24
        tableView.dataSource = coordinator
        tableView.delegate = coordinator
        tableView.doubleClickHandler = { row, column in
            coordinator.activateCell(row: row, column: column)
        }
        coordinator.installColumns(on: tableView)
        tableView.reloadData()
        tableView.layoutSubtreeIfNeeded()
        let rowRect = tableView.rect(ofRow: 0)
        let event = try XCTUnwrap(NSEvent.mouseEvent(
            with: .leftMouseDown,
            location: NSPoint(x: 10, y: rowRect.midY),
            modifierFlags: [],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            eventNumber: 1,
            clickCount: 2,
            pressure: 1
        ))

        tableView.mouseDown(with: event)

        XCTAssertEqual(inspectedCell?.0, 0)
        XCTAssertEqual(inspectedCell?.1, 0)
    }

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
        let headerText = tableView.tableColumns[0].headerCell.attributedStringValue.string
        XCTAssertEqual(headerText, "Tenant\nVARCHAR")
        XCTAssertEqual(tableView.columnAutoresizingStyle, .noColumnAutoresizing)
        XCTAssertEqual(tableView.tableColumns.map(\.minWidth), [60, 60, 60])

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
        let headerText = tableView.tableColumns[0].headerCell.attributedStringValue.string
        XCTAssertEqual(headerText, "email\nVARCHAR")
        XCTAssertEqual(tableView.numberOfRows, 1)
    }

    func testCopyColumnNamePutsTheColumnNameOnTheClipboard() throws {
        let pasteboard = NSPasteboard(name: NSPasteboard.Name("MyDBMSColumnHeaderTests"))

        ColumnHeaderClipboard.copyColumnName("time_created", to: pasteboard)

        XCTAssertEqual(pasteboard.string(forType: .string), "time_created")
    }

    func testCopyColumnNameReplacesEarlierClipboardContents() throws {
        let pasteboard = NSPasteboard(name: NSPasteboard.Name("MyDBMSColumnHeaderTestsReplace"))
        ColumnHeaderClipboard.copyColumnName("id", to: pasteboard)

        ColumnHeaderClipboard.copyColumnName("email", to: pasteboard)

        XCTAssertEqual(pasteboard.string(forType: .string), "email")
    }

    func testClickingNativeHeaderRequestsColumnMenuInsteadOfSorting() {
        var requestedColumn: String?
        let coordinator = TableGridView.Coordinator(snapshot: .sample, onHeaderMenu: {
            requestedColumn = $0
            return nil
        })
        let tableView = NSTableView()
        tableView.delegate = coordinator
        coordinator.installColumns(on: tableView)

        coordinator.tableView(tableView, didClick: tableView.tableColumns[1])

        XCTAssertEqual(requestedColumn, "Table")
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

    func testNewPageReloadDoesNotAutoSelectFirstRow() async {
        var reported: [IndexSet] = []
        let coordinator = TableGridView.Coordinator(snapshot: .sample, onSelectionChange: { reported.append($0) })
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        tableView.delegate = coordinator
        tableView.allowsMultipleSelection = true
        tableView.allowsEmptySelection = false
        coordinator.installColumns(on: tableView)
        tableView.reloadData()
        reported.removeAll()

        let nextPage = TableGridSnapshot(
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            rows: [["Ada"], ["Grace"]]
        )
        coordinator.update(
            snapshot: nextPage,
            onSelectionChange: { reported.append($0) },
            tableView: tableView
        )
        try? await Task.sleep(for: .milliseconds(20))

        // AppKit would otherwise reselect row 0 after the reload and echo it
        // through SwiftUI, reopening row detail on every tab switch.
        XCTAssertEqual(tableView.selectedRowIndexes, IndexSet())
        XCTAssertFalse(reported.contains { !$0.isEmpty })
    }

    func testHeaderTypeLineUsesAppAccentInsteadOfSystemPurple() {
        UserDefaults.standard.removeObject(forKey: Theme.accentHexDefaultsKey)
        let title = GridHeaderTitles.attributedTitle(name: "created_at", type: "datetime(6)")
        let color = title.attribute(
            .foregroundColor,
            at: "created_at".count + 1,
            effectiveRange: nil
        ) as? NSColor
        XCTAssertEqual(color, Theme.accentNS)
        XCTAssertNotEqual(color, NSColor.systemPurple)
    }

    func testFindQueryWashesOnlyMatchingCells() throws {
        let snapshot = TableGridSnapshot(
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            rows: [["Ada Lovelace"], ["Grace Hopper"]]
        )
        let coordinator = TableGridView.Coordinator(snapshot: snapshot, findText: "ada")
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        coordinator.installColumns(on: tableView)

        let hit = try XCTUnwrap(
            coordinator.tableView(tableView, viewFor: tableView.tableColumns[0], row: 0) as? TableGridCellView
        )
        let miss = try XCTUnwrap(
            coordinator.tableView(tableView, viewFor: tableView.tableColumns[0], row: 1) as? TableGridCellView
        )
        XCTAssertNotNil(
            hit.gridTextField.attributedStringValue.attribute(.backgroundColor, at: 0, effectiveRange: nil)
        )
        XCTAssertNil(
            miss.gridTextField.attributedStringValue.attribute(.backgroundColor, at: 0, effectiveRange: nil)
        )
    }

    func testFindTextChangeReloadsCellsWithoutClearingSelection() {
        var selectionCleared = false
        let coordinator = TableGridView.Coordinator(
            snapshot: .sample,
            onSelectionChange: { if $0.isEmpty { selectionCleared = true } },
            selectedRows: IndexSet(integer: 0)
        )
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        tableView.delegate = coordinator
        tableView.allowsMultipleSelection = true
        coordinator.installColumns(on: tableView)
        tableView.reloadData()
        tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)

        // Same row set, highlight-only change: visible cells must repaint
        // while the selection stays exactly where it was.
        coordinator.update(
            snapshot: .sample,
            selectedRows: IndexSet(integer: 0),
            findText: "acme",
            tableView: tableView
        )

        XCTAssertEqual(tableView.selectedRowIndexes, IndexSet(integer: 0))
        XCTAssertFalse(selectionCleared)
    }

    func testScrollTargetRevealsRequestedRow() {
        let rows = (0..<200).map { ["row-\($0)"] }
        let snapshot = TableGridSnapshot(
            columns: [ExplorerColumn(name: "name", type: "VARCHAR", isNullable: false)],
            rows: rows
        )
        let coordinator = TableGridView.Coordinator(snapshot: snapshot)
        let tableView = NSTableView(frame: NSRect(x: 0, y: 0, width: 400, height: 4800))
        tableView.rowHeight = 24
        tableView.dataSource = coordinator
        tableView.delegate = coordinator
        coordinator.installColumns(on: tableView)
        let scrollView = NSScrollView(frame: NSRect(x: 0, y: 0, width: 400, height: 100))
        scrollView.documentView = tableView
        tableView.reloadData()
        tableView.layoutSubtreeIfNeeded()

        coordinator.update(
            snapshot: snapshot,
            scrollToRow: 199,
            scrollGeneration: 1,
            tableView: tableView
        )

        let scrolledY = scrollView.contentView.bounds.origin.y
        XCTAssertGreaterThan(scrolledY, 0)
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

        _ = coordinator.rowContextMenu(
            tableView: tableView,
            clickedRow: 1,
            clickedColumn: 0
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

    private func liveSnapshot(loadedAt: Date) -> TableGridSnapshot {
        let source = ExplorerTableSnapshot(
            table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "events"),
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"], ["2"]],
            offset: 0,
            hasMore: false,
            loadedAt: loadedAt
        )
        return TableGridSnapshot(snapshot: source)
    }

    func testRedeliveredLiveSnapshotCountsAsSameRenderedPage() {
        let fetched = liveSnapshot(loadedAt: Date(timeIntervalSince1970: 1_000))

        // SwiftUI re-delivers an identical page on unrelated state changes;
        // the grid must treat the fresh copy as unchanged without comparing
        // every cell.
        XCTAssertTrue(fetched.isSameRenderedPage(as: TableGridSnapshot(snapshot: ExplorerTableSnapshot(
            table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "events"),
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"], ["2"]],
            offset: 0,
            hasMore: false,
            loadedAt: Date(timeIntervalSince1970: 1_000)
        ))))
    }

    func testNewFetchOfSameShapeIsNotSameRenderedPage() {
        let fetched = liveSnapshot(loadedAt: Date(timeIntervalSince1970: 1_000))
        let refetched = liveSnapshot(loadedAt: Date(timeIntervalSince1970: 2_000))

        XCTAssertFalse(fetched.isSameRenderedPage(as: refetched))
    }

    func testLivePagesFromDifferentTablesAreNeverSameRenderedPage() {
        let date = Date(timeIntervalSince1970: 1_000)
        let events = liveSnapshot(loadedAt: date)
        let otherSource = ExplorerTableSnapshot(
            table: ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "orders"),
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"], ["2"]],
            offset: 0,
            hasMore: false,
            loadedAt: date
        )

        XCTAssertFalse(events.isSameRenderedPage(as: TableGridSnapshot(snapshot: otherSource)))
    }

    func testFixtureSnapshotsFallBackToDeepEquality() {
        let first = TableGridSnapshot(
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"], ["2"]]
        )
        let identical = TableGridSnapshot(
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"], ["2"]]
        )
        let differentValues = TableGridSnapshot(
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"], ["3"]]
        )

        XCTAssertTrue(first.isSameRenderedPage(as: identical))
        XCTAssertFalse(first.isSameRenderedPage(as: differentValues))
    }

    func testFixtureAndLiveSnapshotsNeverCountAsSameRenderedPage() {
        let live = liveSnapshot(loadedAt: Date(timeIntervalSince1970: 1_000))
        let fixture = TableGridSnapshot(
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"], ["2"]]
        )

        XCTAssertFalse(live.isSameRenderedPage(as: fixture))
        XCTAssertFalse(fixture.isSameRenderedPage(as: live))
    }
}
