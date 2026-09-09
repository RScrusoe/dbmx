@testable import DBMSUI
import AppKit
import DBMSFFI
import XCTest

@MainActor
final class GridSortIndicatorTests: XCTestCase {
    private let snapshot = TableGridSnapshot.sample

    private func makeCoordinator() -> TableGridView.Coordinator {
        TableGridView.Coordinator(snapshot: snapshot)
    }

    private func makeTableView(coordinator: TableGridView.Coordinator) -> NSTableView {
        let tableView = NSTableView()
        tableView.dataSource = coordinator
        tableView.delegate = coordinator
        coordinator.installColumns(on: tableView)
        return tableView
    }

    private func apply(
        _ coordinator: TableGridView.Coordinator,
        column: String,
        direction: ExplorerTableSortDirection,
        tableView: NSTableView
    ) {
        coordinator.update(
            snapshot: snapshot,
            sortColumn: column,
            sortDirection: direction,
            tableView: tableView
        )
    }

    func testIndicatorAppliesOnceForUnchangedSortState() {
        let coordinator = makeCoordinator()
        let tableView = makeTableView(coordinator: coordinator)

        apply(coordinator, column: "Table", direction: .descending, tableView: tableView)
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 1)
        XCTAssertNotNil(tableView.indicatorImage(in: tableView.tableColumns[1]))

        apply(coordinator, column: "Table", direction: .descending, tableView: tableView)
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 1, "unchanged sort state must early-return")
    }

    func testDirectionChangeReappliesWithMatchingState() {
        let coordinator = makeCoordinator()
        let tableView = makeTableView(coordinator: coordinator)

        apply(coordinator, column: "Rows", direction: .ascending, tableView: tableView)
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 1)
        XCTAssertNotNil(tableView.indicatorImage(in: tableView.tableColumns[2]))
        XCTAssertNil(tableView.indicatorImage(in: tableView.tableColumns[0]))

        apply(coordinator, column: "Rows", direction: .descending, tableView: tableView)
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 2)
        XCTAssertEqual(coordinator.lastAppliedSortDirection, .descending)
        XCTAssertEqual(coordinator.lastAppliedSortColumn, "Rows")
    }

    func testColumnReinstallForcesSingleReapplyAtSameSortState() {
        let coordinator = makeCoordinator()
        let tableView = makeTableView(coordinator: coordinator)
        apply(coordinator, column: "Tenant", direction: .ascending, tableView: tableView)
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 1)

        for column in tableView.tableColumns {
            tableView.removeTableColumn(column)
        }
        coordinator.installColumns(on: tableView)
        XCTAssertNil(coordinator.lastAppliedSortColumn, "rebuilt columns must invalidate the memo")

        apply(coordinator, column: "Tenant", direction: .ascending, tableView: tableView)
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 2)
        XCTAssertNotNil(tableView.indicatorImage(in: tableView.tableColumns[0]))
    }

    func testUpdatePathKeepsMemoCoherentAcrossSnapshotRefresh() {
        let coordinator = makeCoordinator()
        let tableView = makeTableView(coordinator: coordinator)

        apply(coordinator, column: "Table", direction: .ascending, tableView: tableView)
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 1)

        apply(coordinator, column: "Table", direction: .ascending, tableView: tableView)
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 1)

        apply(coordinator, column: "Table", direction: .descending, tableView: tableView)
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 2)
    }

    func testScopeChangeReappliesIndicator() {
        let coordinator = makeCoordinator()
        let tableView = makeTableView(coordinator: coordinator)

        apply(coordinator, column: "Table", direction: .descending, tableView: tableView)
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 1)

        coordinator.update(
            snapshot: snapshot,
            sortColumn: "Table",
            sortDirection: .descending,
            sortScope: .currentPage,
            tableView: tableView
        )
        XCTAssertEqual(coordinator.sortIndicatorApplicationCount, 2)
        XCTAssertEqual(coordinator.lastAppliedSortScope, .currentPage)
        XCTAssertNotNil(tableView.indicatorImage(in: tableView.tableColumns[1]))
    }
}
