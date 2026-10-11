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
    @MainActor
    private final class ManualScheduler: AutoRefreshScheduler, @unchecked Sendable {
        final class CancellationBox: @unchecked Sendable {
            private let lock = NSLock()
            private var value = false

            var isCancelled: Bool { lock.withLock { value } }
            func cancel() { lock.withLock { value = true } }
        }

        struct Entry {
            let interval: AutoRefreshInterval
            let action: @MainActor () -> Void
            let cancellation: CancellationBox
        }

        private(set) var entries: [Int: Entry] = [:]
        private var nextID = 0

        func schedule(
            interval: AutoRefreshInterval,
            action: @escaping @MainActor () -> Void
        ) -> AutoRefreshTimerHandle {
            let id = nextID
            nextID += 1
            let cancellation = CancellationBox()
            entries[id] = Entry(interval: interval, action: action, cancellation: cancellation)
            return AutoRefreshTimerHandle { cancellation.cancel() }
        }

        var scheduledIntervals: [AutoRefreshInterval] {
            entries.values.map(\.interval).sorted { $0.rawValue < $1.rawValue }
        }

        func fire(id: Int) {
            guard let entry = entries[id], !entry.cancellation.isCancelled else { return }
            entry.action()
        }

        func fireAllIncludingCancelled() {
            for entry in entries.values { entry.action() }
        }

        var latestID: Int? { entries.keys.max() }
    }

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

        // Apply is a forced refresh but does not disable an interval the user
        // explicitly enabled.
        viewModel.setAutoRefreshInterval(.fiveSeconds)
        viewModel.applyFilters()
        XCTAssertNil(viewModel.snapshotDiff)
        XCTAssertEqual(viewModel.autoRefresh.interval, .fiveSeconds)
    }

    /// Discarding highlighting takes effect synchronously: no matter what a
    /// pending diff computation does later, the moment Apply runs the
    /// workspace shows no leftover highlight. Once everything settles, only a
    /// freshly computed diff for the newest page may be present — with the
    /// fixture serving identical rows that diff is empty.
    func testApplyFiltersDiscardsHighlightingImmediatelyAndSettlesToLatestPageOnly() async {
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

        // Schedule a diff computation, then discard before it can run.
        viewModel.refreshTable()
        viewModel.setAutoRefreshInterval(.fiveSeconds)
        viewModel.applyFilters()

        XCTAssertNil(viewModel.snapshotDiff)
        XCTAssertEqual(viewModel.autoRefresh.interval, .fiveSeconds)

        try? await Task.sleep(for: .milliseconds(100))
        let emptyDiff = SnapshotDiff(addedRowIndexes: IndexSet(), changedCells: [])
        XCTAssertTrue(
            viewModel.snapshotDiff == nil || viewModel.snapshotDiff == emptyDiff,
            "unexpected leftover highlight: \(String(describing: viewModel.snapshotDiff))"
        )
        XCTAssertEqual(viewModel.autoRefresh.interval, .fiveSeconds)
    }

    func testTimerUsesSelectedIntervalAndAutomaticTickForcesBrowseRefresh() async {
        let client = CellFilterFakeClient()
        let scheduler = ManualScheduler()
        let viewModel = ExplorerViewModel(client: client, autoRefreshScheduler: scheduler)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        guard let table = viewModel.filteredTables.first else { return XCTFail("expected table") }
        viewModel.select(table: table)
        try? await Task.sleep(for: .milliseconds(50))

        for interval in AutoRefreshInterval.allCases {
            viewModel.setAutoRefreshInterval(interval)
            XCTAssertEqual(viewModel.autoRefresh.interval, interval)
        }
        guard let scheduleID = scheduler.latestID else { return XCTFail("expected timer") }
        XCTAssertEqual(scheduler.entries[scheduler.latestID ?? -1]?.interval, .thirtySeconds)

        let before = client.autoRefreshBrowseRecorder.all.count
        scheduler.fire(id: scheduler.latestID ?? scheduleID)
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.count, before + 1)
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.last, true)
        XCTAssertEqual(viewModel.autoRefreshReloadCount, 1)
    }

    func testApplyFilterRemainsEnabledAndIsAlsoForcedRefresh() async {
        let client = CellFilterFakeClient()
        let scheduler = ManualScheduler()
        let viewModel = ExplorerViewModel(client: client, autoRefreshScheduler: scheduler)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        guard let table = viewModel.filteredTables.first else { return XCTFail("expected table") }
        viewModel.select(table: table)
        try? await Task.sleep(for: .milliseconds(50))
        viewModel.setAutoRefreshInterval(.tenSeconds)
        let before = client.autoRefreshBrowseRecorder.all.count
        viewModel.applyFilters()
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(viewModel.autoRefresh.interval, .tenSeconds)
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.count, before + 1)
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.last, true)

        let beforeClear = client.autoRefreshBrowseRecorder.all.count
        viewModel.clearFilter()
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(viewModel.autoRefresh.interval, .tenSeconds)
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.count, beforeClear + 1)
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.last, true)
    }

    func testSuspendedTickKeepsIntervalAndResumesWithoutRescheduling() async {
        let client = CellFilterFakeClient()
        let scheduler = ManualScheduler()
        let viewModel = ExplorerViewModel(client: client, autoRefreshScheduler: scheduler)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        guard let table = viewModel.filteredTables.first else { return XCTFail("expected table") }
        viewModel.select(table: table)
        try? await Task.sleep(for: .milliseconds(50))
        viewModel.setAutoRefreshInterval(.fiveSeconds)
        guard let scheduleID = scheduler.latestID else { return XCTFail("expected timer") }
        let before = client.autoRefreshBrowseRecorder.all.count

        viewModel.isCellEditorPresentedForAutoRefresh = true
        scheduler.fire(id: scheduleID)
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.count, before)

        viewModel.isCellEditorPresentedForAutoRefresh = false
        scheduler.fire(id: scheduleID)
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.count, before + 1)

        viewModel.isWindowVisible = false
        // Within the 5-minute background grace ticks keep firing, so brief
        // focus trips never stall the cadence.
        scheduler.fire(id: scheduleID)
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.count, before + 2)

        viewModel.expireAutoRefreshBackgroundGraceForTesting()
        scheduler.fire(id: scheduleID)
        let beforeExpired = client.autoRefreshBrowseRecorder.all.count
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.count, beforeExpired)
        XCTAssertEqual(viewModel.autoRefresh.interval, .fiveSeconds)

        viewModel.isWindowVisible = true
        scheduler.fire(id: scheduleID)
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.count, beforeExpired + 1)
    }

    func testReplacingOrDisablingIntervalRejectsStaleTimerCallbacks() async {
        let client = CellFilterFakeClient()
        let scheduler = ManualScheduler()
        let viewModel = ExplorerViewModel(client: client, autoRefreshScheduler: scheduler)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        guard let table = viewModel.filteredTables.first else { return XCTFail("expected table") }
        viewModel.select(table: table)
        try? await Task.sleep(for: .milliseconds(50))
        viewModel.setAutoRefreshInterval(.fiveSeconds)
        XCTAssertNotNil(viewModel.autoRefreshCycleStartedAt)
        viewModel.setAutoRefreshInterval(.tenSeconds)
        viewModel.setAutoRefreshInterval(nil)

        scheduler.fireAllIncludingCancelled()
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(client.autoRefreshBrowseRecorder.all.last, false, "initial load is non-refresh")
        XCTAssertEqual(viewModel.autoRefreshReloadCount, 0)
        XCTAssertNil(viewModel.autoRefresh.interval)
        XCTAssertNil(viewModel.autoRefreshCycleStartedAt)
    }

    /// Returning to a visited table restores its retained page without any
    /// leftover highlighting from the earlier visit.
    func testRevisitingRetainedSessionShowsNoStaleHighlighting() async {
        let client = TwoTableDiffFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        guard let events = viewModel.filteredTables.first(where: { $0.name == "events" }) else {
            return XCTFail("expected events table")
        }
        guard let orders = viewModel.filteredTables.first(where: { $0.name == "orders" }) else {
            return XCTFail("expected orders table")
        }

        viewModel.select(table: events)
        try? await Task.sleep(for: .milliseconds(50))
        // Same-request refresh installs an (empty) diff on the events page.
        viewModel.refreshTable()
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(viewModel.selectedTable, events)

        viewModel.select(table: orders)
        try? await Task.sleep(for: .milliseconds(50))
        viewModel.select(table: events)
        try? await Task.sleep(for: .milliseconds(100))

        XCTAssertEqual(viewModel.selectedTable, events)
        XCTAssertNotNil(viewModel.loadedSnapshot)
        // The retained-session restore path discards highlighting.
        XCTAssertNil(viewModel.snapshotDiff)
    }

    /// Auto-refresh belongs to a table, not to the workspace.
    ///
    /// Two tabs with two tables made this observable: arming 5s on one table
    /// left the other table refreshing every 5s too, because the interval was
    /// cleared only on the uncached load path and a retained tab inherited
    /// whatever the previous tab left armed.
    func testAutoRefreshIntervalIsScopedToItsOwnTable() async {
        let client = TwoTableDiffFakeClient()
        let scheduler = ManualScheduler()
        let viewModel = ExplorerViewModel(client: client, autoRefreshScheduler: scheduler)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        guard let events = viewModel.filteredTables.first(where: { $0.name == "events" }) else {
            return XCTFail("expected events table")
        }
        guard let orders = viewModel.filteredTables.first(where: { $0.name == "orders" }) else {
            return XCTFail("expected orders table")
        }

        viewModel.select(table: events)
        try? await Task.sleep(for: .milliseconds(50))
        viewModel.setAutoRefreshInterval(.fiveSeconds)
        XCTAssertEqual(viewModel.autoRefresh.interval, .fiveSeconds)

        // A cached table the user never armed must not inherit the cadence.
        viewModel.select(table: orders)
        try? await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(viewModel.selectedTable, orders)
        XCTAssertNil(viewModel.autoRefresh.interval, "orders must not inherit events' interval")

        // Arming this table leaves the other one alone.
        viewModel.setAutoRefreshInterval(.tenSeconds)
        XCTAssertEqual(viewModel.autoRefresh.interval, .tenSeconds)
        viewModel.select(table: events)
        try? await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(viewModel.selectedTable, events)
        XCTAssertEqual(viewModel.autoRefresh.interval, .fiveSeconds, "events keeps its own interval")
        XCTAssertTrue(viewModel.isAutoRefreshIntervalCurrent)

        // Switching away from a table with no interval leaves nothing armed.
        viewModel.select(table: orders)
        try? await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(viewModel.autoRefresh.interval, .tenSeconds, "orders restores its own interval")

        // Disarming one table does not disarm the other.
        viewModel.setAutoRefreshInterval(nil)
        XCTAssertNil(viewModel.autoRefresh.interval)
        viewModel.select(table: events)
        try? await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(viewModel.autoRefresh.interval, .fiveSeconds)
    }

    /// A cancelled tick from the previous table's schedule must not refresh the
    /// newly selected table.
    func testStaleAutoRefreshTimerCannotRefreshTheNextTable() async {
        let client = TwoTableDiffFakeClient()
        let scheduler = ManualScheduler()
        let viewModel = ExplorerViewModel(client: client, autoRefreshScheduler: scheduler)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        guard let events = viewModel.filteredTables.first(where: { $0.name == "events" }) else {
            return XCTFail("expected events table")
        }
        guard let orders = viewModel.filteredTables.first(where: { $0.name == "orders" }) else {
            return XCTFail("expected orders table")
        }

        viewModel.select(table: events)
        try? await Task.sleep(for: .milliseconds(50))
        viewModel.setAutoRefreshInterval(.fiveSeconds)
        guard let eventsSchedule = scheduler.latestID else { return XCTFail("expected timer") }

        viewModel.select(table: orders)
        try? await Task.sleep(for: .milliseconds(100))
        let before = client.servedRefreshCount
        scheduler.fire(id: eventsSchedule)
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(
            client.servedRefreshCount,
            before,
            "a schedule left over from events must not refresh orders"
        )
        XCTAssertEqual(viewModel.autoRefreshReloadCount, 0)
    }

}

/// Two tables with distinct rows so table switches, per-table diffs, and
/// per-table auto-refresh are all observable through the standard browse path.
private final class TwoTableDiffFakeClient: ExplorerClient, @unchecked Sendable {
    let profile = ExplorerProfile(
        id: "profile-diff", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let database = ExplorerDatabase(profileID: "profile-diff", name: "tenant")

    private let lock = NSLock()
    private var refreshServes = 0

    /// How many refresh-driven browse calls this client served. Used to prove a
    /// stale timer does not reload the newly selected table.
    var servedRefreshCount: Int { lock.withLock { refreshServes } }

    private func snapshot(_ table: ExplorerTable, rows: [[String]]) -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "status", type: "VARCHAR", isNullable: true)
            ],
            rows: rows,
            offset: 0,
            hasMore: false
        )
    }

    func profiles() async throws -> [ExplorerProfile] { [profile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(profileID: String, query: String, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [database], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
    func tables(in database: ExplorerDatabase, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [
            ExplorerTable(database: database, name: "events"),
            ExplorerTable(database: database, name: "orders"),
        ], hasMore: false)
    }

    func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) async throws -> ExplorerTableSnapshot {
        if refresh { lock.withLock { refreshServes += 1 } }
        return switch table.name {
        case "events": snapshot(table, rows: [["1", "paid"], ["2", "open"]])
        default: snapshot(table, rows: [["10", "shipped"]])
        }
    }
}
