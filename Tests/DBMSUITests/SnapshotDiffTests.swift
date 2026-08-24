@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

final class SnapshotDiffTests: XCTestCase {
    private func snapshot(
        rows: [[String]],
        offset: Int = 0,
        pageSize: ExplorerBrowsePageSize = .twentyFive,
        sortColumn: String = "",
        filters: [ExplorerTableFilter] = []
    ) -> ExplorerTableSnapshot {
        let table = ExplorerTable(
            database: ExplorerDatabase(profileID: "p", name: "tenant"),
            name: "events"
        )
        return ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "status", type: "VARCHAR", isNullable: true),
                ExplorerColumn(name: "amount", type: "DECIMAL", isNullable: true)
            ],
            rows: rows,
            offset: offset,
            hasMore: false
        )
    }

    private func request(offset: Int = 0) -> ExplorerTableBrowseRequest {
        ExplorerTableBrowseRequest(offset: offset, pageSize: .twentyFive)
    }

    private func table() -> ExplorerTable {
        ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "events")
    }

    func testAddedRowsAreMarkedAndDeletedRowsSimplyDisappear() {
        let previous = snapshot(rows: [["1", "a", ""], ["2", "b", ""]])
        let current = snapshot(rows: [["2", "b", ""], ["3", "c", ""]])

        let diff = SnapshotDiffer.diff(previous: previous, current: current)

        XCTAssertEqual(diff?.addedRowIndexes, IndexSet([1]))
        XCTAssertTrue(diff?.changedCells.isEmpty ?? false)
    }

    func testChangedCellsHighlightOnlyChangedColumns() {
        let previous = snapshot(rows: [["1", "a", "10"], ["2", "b", ""]])
        let current = snapshot(rows: [["1", "changed", "10"], ["2", "b", ""]])

        let diff = SnapshotDiffer.diff(previous: previous, current: current)

        XCTAssertEqual(diff?.addedRowIndexes, IndexSet())
        XCTAssertEqual(diff?.changedCells.count, 1)
        XCTAssertEqual(diff?.changedCells.first?.row, 0)
        XCTAssertEqual(diff?.changedCells.first?.column, 1)
    }

    func testPrimaryKeyChangeReadsAsAddNotModify() {
        let previous = snapshot(rows: [["1", "a", ""]])
        let current = snapshot(rows: [["9", "a", ""]])

        let diff = SnapshotDiffer.diff(previous: previous, current: current)

        XCTAssertEqual(diff?.addedRowIndexes, IndexSet([0]))
        XCTAssertTrue(diff?.changedCells.isEmpty ?? false)
    }

    func testCompositePrimaryKeysRequireFullTupleMatch() {
        var composite = snapshot(rows: [])
        composite = ExplorerTableSnapshot(
            table: composite.table,
            columns: [
                ExplorerColumn(name: "tenant", type: "VARCHAR", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "value", type: "VARCHAR", isNullable: true)
            ],
            rows: [["a", "1", "x"], ["a", "2", "y"], ["b", "1", "z"]],
            offset: 0,
            hasMore: false
        )
        let next = ExplorerTableSnapshot(
            table: composite.table,
            columns: composite.columns,
            rows: [["a", "1", "CHANGED"], ["a", "2", "y"], ["b", "1", "z"]],
            offset: 0,
            hasMore: false
        )

        let diff = SnapshotDiffer.diff(previous: composite, current: next)

        XCTAssertEqual(diff?.addedRowIndexes, IndexSet())
        XCTAssertEqual(diff?.changedCells, [SnapshotDiffCell(row: 0, column: 2)])
    }

    func testPKLessTableReturnsNilAndSkipsHighlightingSafely() {
        let pkLess = ExplorerTableSnapshot(
            table: table(),
            columns: [ExplorerColumn(name: "note", type: "TEXT", isNullable: true)],
            rows: [["hello"]],
            offset: 0,
            hasMore: false
        )

        XCTAssertNil(SnapshotDiffer.diff(previous: pkLess, current: pkLess))
    }

    func testRequestMatchingRequiresSameTableAndShape() {
        let sameTable = table()
        let otherTable = ExplorerTable(database: ExplorerDatabase(profileID: "p", name: "tenant"), name: "other")

        XCTAssertTrue(SnapshotDiffer.requestsMatch(request(), request(), table: sameTable, table: sameTable))
        XCTAssertFalse(SnapshotDiffer.requestsMatch(request(), request(offset: 25), table: sameTable, table: sameTable))
        XCTAssertFalse(SnapshotDiffer.requestsMatch(request(), request(), table: sameTable, table: otherTable))
        XCTAssertFalse(SnapshotDiffer.requestsMatch(nil, request(), table: nil, table: sameTable))
    }

    func testChangedCellSetMirrorsChangedCellsForConstantTimeLookup() {
        let previous = snapshot(rows: [["1", "a", "10"], ["2", "b", ""], ["3", "c", ""]])
        let current = snapshot(rows: [["1", "x", "10"], ["2", "b", "9"], ["3", "c", ""]])

        let diff = SnapshotDiffer.diff(previous: previous, current: current)

        XCTAssertEqual(diff?.changedCellSet.count, 2)
        XCTAssertTrue(diff?.changedCellSet.contains(SnapshotDiffCell(row: 0, column: 1)) ?? false)
        XCTAssertTrue(diff?.changedCellSet.contains(SnapshotDiffCell(row: 1, column: 2)) ?? false)
        XCTAssertEqual(Set(diff?.changedCells ?? []), diff?.changedCellSet)
    }

    func testEmptyDiffHasEmptyChangedCellSet() {
        let page = snapshot(rows: [["1", "a", ""]])

        let diff = SnapshotDiffer.diff(previous: page, current: page)

        XCTAssertEqual(diff?.changedCells, [])
        XCTAssertEqual(diff?.changedCellSet, Set())
    }
}

@MainActor
final class AutoRefreshLogicTests: XCTestCase {
    func testOffByDefaultAndNeverFiresWithoutInterval() {
        XCTAssertFalse(TableAutoRefresh().isActive)
        XCTAssertFalse(TableAutoRefresh().shouldFire)
        // Even with blocking conditions set, a set interval is suspended not off.
        let active = TableAutoRefresh(interval: .fiveSeconds)
        XCTAssertTrue(active.isActive)
        XCTAssertTrue(active.shouldFire)
    }

    func testSuspensionConditionsBlockTicksButKeepInterval() {
        let base = TableAutoRefresh(interval: .tenSeconds)
        XCTAssertTrue(base.with(isCellEditorOpen: true).isSuspended)
        XCTAssertFalse(base.with(isCellEditorOpen: true).shouldFire)
        XCTAssertTrue(base.with(isQueryRunning: true).isSuspended)
        XCTAssertTrue(base.with(hasUnappliedFilterEdits: true).isSuspended)
        XCTAssertTrue(base.with(isWindowVisible: false).isSuspended)
        // Resumes when the condition ends.
        XCTAssertFalse(base.with(isWindowVisible: false).with(isWindowVisible: true).isSuspended)
    }

    func testIntervalChoicesAreFixed() {
        XCTAssertEqual(AutoRefreshInterval.allCases.map(\.rawValue), [5, 10, 30])
    }

    func testIdenticalRefreshInstallsDiffAndFilterChangeClearsIt() async {
        let client = CellFilterFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        if let table = viewModel.filteredTables.first {
            viewModel.select(table: table)
        }
        try? await Task.sleep(for: .milliseconds(50))
        guard viewModel.loadedSnapshot != nil else { return XCTFail("expected snapshot") }

        // An explicit refresh with unchanged controls diffs against the
        // previous page. The fake serves identical rows, so nothing changed.
        viewModel.refreshTable()
        try? await Task.sleep(for: .milliseconds(50))
        let emptyDiff = SnapshotDiff(addedRowIndexes: IndexSet(), changedCells: [])
        XCTAssertEqual(viewModel.snapshotDiff, emptyDiff)

        // Any filter change clears highlighting and resets auto-refresh off.
        viewModel.setAutoRefreshInterval(.fiveSeconds)
        viewModel.applyFilters()
        XCTAssertNil(viewModel.snapshotDiff)
        XCTAssertNil(viewModel.autoRefresh.interval)
    }
}
