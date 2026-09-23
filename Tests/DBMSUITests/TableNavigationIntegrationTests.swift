@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

private final class NavigationSessionCache: @unchecked Sendable {
    private let lock = NSLock()
    private var states: [String: ExplorerTableSessionState] = [:]

    func value(sessionID: String, table: ExplorerTable) -> ExplorerTableSessionState? {
        lock.withLock { states["\(sessionID):\(table.id)"] }
    }

    func store(_ state: ExplorerTableSessionState, sessionID: String, table: ExplorerTable) {
        lock.withLock { states["\(sessionID):\(table.id)"] = state }
    }
}

private final class NavigationBrowseRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [(table: String, request: ExplorerTableBrowseRequest, refresh: Bool)] = []

    func append(tableName: String, request: ExplorerTableBrowseRequest, refresh: Bool) {
        lock.withLock { values.append((tableName, request, refresh)) }
    }

    var count: Int { lock.withLock { values.count } }

    var lastRefresh: Bool? { lock.withLock { values.last?.refresh } }
}

/// Serves two databases so cross-tab scenarios can pin each tab to a distinct
/// database without interference.
private struct NavigationFakeClient: ExplorerClient {
    let profile = ExplorerProfile(
        id: "profile-a", name: "Staging", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let tenantA = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
    let tenantB = ExplorerDatabase(profileID: "profile-a", name: "tenant_b")
    let tenantC = ExplorerDatabase(profileID: "profile-a", name: "tenant_c")

    var users: ExplorerTable { ExplorerTable(database: tenantA, name: "users") }
    var tenantUsers: ExplorerTable { ExplorerTable(database: tenantA, name: "tenant_users") }
    var auditEvents: ExplorerTable { ExplorerTable(database: tenantA, name: "audit_events") }
    var tenantsX: ExplorerTable { ExplorerTable(database: tenantB, name: "tenants_x") }
    var orders: ExplorerTable { ExplorerTable(database: tenantC, name: "orders") }

    let browseRecorder = NavigationBrowseRecorder()
    let cache = NavigationSessionCache()

    private var tablesByDatabase: [String: [ExplorerTable]] {
        [
            tenantA.name: [users, tenantUsers, auditEvents],
            tenantB.name: [tenantsX],
            tenantC.name: [orders]
        ]
    }

    func profiles() async throws -> [ExplorerProfile] { [profile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [tenantA, tenantB, tenantC], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        [tenantA.name: tenantA, tenantB.name: tenantB, tenantC.name: tenantC][database]
    }
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: tablesByDatabase[database.name] ?? [], hasMore: false)
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")],
            rows: [["1"]],
            offset: request.offset,
            hasMore: false
        )
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        if !refresh, let cached = cache.value(sessionID: sessionID, table: table), cached.request == request {
            return cached.snapshot
        }
        browseRecorder.append(tableName: table.name, request: request, refresh: refresh)
        let snapshot = try await browse(table: table, request: request, refresh: refresh)
        cache.store(ExplorerTableSessionState(request: request, snapshot: snapshot), sessionID: sessionID, table: table)
        return snapshot
    }

    func restoreTableSession(
        sessionID: String,
        table: ExplorerTable
    ) async throws -> ExplorerTableSessionState? {
        cache.value(sessionID: sessionID, table: table)
    }

    func clearTableSession(sessionID: String) async throws {}
}

@MainActor
final class TableNavigationIntegrationTests: XCTestCase {
    private func makeViewModel() -> (ExplorerViewModel, NavigationFakeClient) {
        let client = NavigationFakeClient()
        return (ExplorerViewModel(client: client), client)
    }

    private func settle() async {
        for _ in 0..<10 { await Task.yield() }
    }

    private func applyFilter(_ viewModel: ExplorerViewModel, value: String) {
        let row = try! XCTUnwrap(viewModel.filterRows.first)
        viewModel.setFilterRowEnabled(row.id, enabled: true)
        viewModel.setFilterRowOperator(row.id, operator: .equal)
        viewModel.setFilterRowValue(row.id, value: value)
        viewModel.applyFilters()
    }

    func testBackRestoresPreviousTableWithAppliedFiltersWithoutRefetching() async {
        let (viewModel, client) = makeViewModel()

        viewModel.select(database: client.tenantA)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        viewModel.setSortColumn("id")
        viewModel.setSortDirection(.descending)
        await settle()
        applyFilter(viewModel, value: "42")
        await settle()
        let appliedRequest = viewModel.activeBrowseRequest

        viewModel.select(table: client.auditEvents)
        await settle()
        XCTAssertEqual(viewModel.selectedTable, client.auditEvents)
        let countBeforeBack = client.browseRecorder.count

        viewModel.goToPreviousTable()
        await settle()

        XCTAssertEqual(viewModel.selectedTable, client.users)
        XCTAssertEqual(viewModel.activeBrowseRequest, appliedRequest)
        XCTAssertEqual(viewModel.sortColumn, "id")
        XCTAssertEqual(viewModel.sortDirection, .descending)
        let restoredRow = try! XCTUnwrap(viewModel.filterRows.first)
        XCTAssertTrue(restoredRow.isEnabled)
        XCTAssertEqual(restoredRow.value, "42")
        // Returning to users must reuse the retained snapshot, not refetch:
        // the count before and after the jump must match. The absolute total
        // is intentionally not asserted — rapid superseded loads may coalesce
        // before dispatching.
        XCTAssertEqual(client.browseRecorder.count, countBeforeBack, "returning to users must reuse the retained snapshot, not refetch")
        XCTAssertEqual(client.browseRecorder.lastRefresh, false)
    }

    func testExplicitRefreshAfterBackDoesRefetch() async {
        let (viewModel, client) = makeViewModel()
        viewModel.select(database: client.tenantA)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        applyFilter(viewModel, value: "42")
        await settle()
        viewModel.select(table: client.tenantUsers)
        await settle()
        viewModel.goToPreviousTable()
        await settle()
        let countBeforeRefresh = client.browseRecorder.count

        viewModel.refreshTable()
        await settle()

        XCTAssertEqual(client.browseRecorder.count, countBeforeRefresh + 1)
        XCTAssertEqual(client.browseRecorder.lastRefresh, true)
    }

    func testForwardReturnsToTableIncludingLaterFilterEditsMadeThere() async {
        let (viewModel, client) = makeViewModel()

        viewModel.select(database: client.tenantA)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        applyFilter(viewModel, value: "42")
        await settle()
        viewModel.select(table: client.auditEvents)
        await settle()

        viewModel.goToPreviousTable()
        await settle()
        viewModel.goToNextTable()
        await settle()
        XCTAssertEqual(viewModel.selectedTable, client.auditEvents)

        applyFilter(viewModel, value: "99")
        await settle()

        viewModel.goToPreviousTable()
        await settle()
        XCTAssertEqual(viewModel.selectedTable, client.users)
        XCTAssertEqual(viewModel.filterRows.first?.value, "42", "users must keep its own original filters")

        viewModel.goToNextTable()
        await settle()
        XCTAssertEqual(viewModel.selectedTable, client.auditEvents)
        XCTAssertEqual(viewModel.filterRows.first?.value, "99", "audit_events must show the filters edited after returning")
        XCTAssertEqual(client.browseRecorder.count, 4, "navigation jumps restore snapshots; only the deliberate re-filter refetches")
    }

    func testFilterChangesWithinSameTableNeverCreateHistory() async {
        let (viewModel, client) = makeViewModel()
        viewModel.select(table: client.users)
        await settle()

        applyFilter(viewModel, value: "1")
        await settle()
        applyFilter(viewModel, value: "2")
        await settle()
        viewModel.clearFilter()
        await settle()

        XCTAssertFalse(viewModel.canGoToPreviousTable)
        XCTAssertFalse(viewModel.canGoToNextTable)
    }

    func testCrossTabBackActivatesOwningTabAndForwardReturns() async {
        let (viewModel, client) = makeViewModel()
        viewModel.select(database: client.tenantA)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        let firstTabID = viewModel.activeContextID

        viewModel.addContext()
        let secondTabID = viewModel.activeContextID
        viewModel.select(database: client.tenantB)
        await settle()
        viewModel.select(table: client.tenantsX)
        await settle()

        viewModel.goToPreviousTable()
        await settle()
        XCTAssertEqual(viewModel.activeContextID, firstTabID)
        XCTAssertEqual(viewModel.selectedTable, client.users)

        viewModel.goToNextTable()
        await settle()
        XCTAssertEqual(viewModel.activeContextID, secondTabID)
        XCTAssertEqual(viewModel.selectedTable, client.tenantsX)
    }

    func testManualTabSwitchRecordsTransitionSoBackUndoesIt() async {
        let (viewModel, client) = makeViewModel()
        viewModel.select(database: client.tenantA)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        let firstTabID = viewModel.activeContextID
        viewModel.addContext()
        let secondTabID = viewModel.activeContextID
        viewModel.select(database: client.tenantB)
        await settle()
        viewModel.select(table: client.tenantsX)
        await settle()

        viewModel.activateContext(firstTabID)
        await settle()
        XCTAssertTrue(viewModel.canGoToPreviousTable, "switching to a tab showing a different table records where the user was")

        viewModel.goToPreviousTable()
        await settle()
        XCTAssertEqual(viewModel.activeContextID, secondTabID)
        XCTAssertEqual(viewModel.selectedTable, client.tenantsX)

        viewModel.goToNextTable()
        await settle()
        XCTAssertEqual(viewModel.activeContextID, firstTabID)
        XCTAssertEqual(viewModel.selectedTable, client.users)
    }

    func testClosingATabRemovesItsEntriesFromHistory() async {
        let (viewModel, client) = makeViewModel()
        viewModel.select(database: client.tenantA)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        let firstTabID = viewModel.activeContextID
        viewModel.select(table: client.tenantUsers)
        await settle()
        viewModel.addContext()
        viewModel.select(database: client.tenantB)
        await settle()
        viewModel.select(table: client.tenantsX)
        await settle()
        XCTAssertTrue(viewModel.canGoToPreviousTable)

        viewModel.closeContext(firstTabID)
        await settle()

        XCTAssertFalse(viewModel.canGoToPreviousTable, "entries owned by a closed tab are unreachable")
        XCTAssertEqual(viewModel.selectedTable, client.tenantsX)
    }

    func testEntriesStaledByADatabaseChangeAreSkippedInsteadOfBreakingNavigation() async {
        let (viewModel, client) = makeViewModel()
        viewModel.select(database: client.tenantA)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        viewModel.select(table: client.tenantUsers)
        await settle()

        viewModel.select(database: client.tenantB)
        await settle()
        viewModel.select(table: client.tenantsX)
        await settle()
        XCTAssertTrue(viewModel.canGoToPreviousTable)

        viewModel.goToPreviousTable()
        await settle()

        XCTAssertFalse(viewModel.canGoToPreviousTable, "both stale entries point into a database this tab has left")
        XCTAssertEqual(viewModel.selectedTable, client.tenantsX)
    }

    func testHardStopsDoNothingAtOldestAndNewestEnds() async {
        let (viewModel, client) = makeViewModel()
        viewModel.select(database: client.tenantA)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        viewModel.select(table: client.tenantUsers)
        await settle()
        viewModel.select(table: client.auditEvents)
        await settle()
        XCTAssertEqual(client.browseRecorder.count, 3)

        viewModel.goToPreviousTable()
        await settle()
        viewModel.goToPreviousTable()
        await settle()
        XCTAssertEqual(viewModel.selectedTable, client.users)
        XCTAssertFalse(viewModel.canGoToPreviousTable)

        viewModel.goToPreviousTable()
        viewModel.goToPreviousTable()
        await settle()
        XCTAssertEqual(viewModel.selectedTable, client.users, "oldest end is a hard stop")
        XCTAssertEqual(client.browseRecorder.count, 3, "hard stops never trigger loads")

        viewModel.goToNextTable()
        await settle()
        viewModel.goToNextTable()
        await settle()
        XCTAssertEqual(viewModel.selectedTable, client.auditEvents)
        XCTAssertFalse(viewModel.canGoToNextTable)

        viewModel.goToNextTable()
        viewModel.goToNextTable()
        await settle()
        XCTAssertEqual(viewModel.selectedTable, client.auditEvents, "newest end is a hard stop")
        XCTAssertEqual(client.browseRecorder.count, 3)
    }

    func testDuplicatingATabShowsTheSameTableWithoutCreatingHistory() async {
        let (viewModel, client) = makeViewModel()
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.tenantA)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        applyFilter(viewModel, value: "42")
        await settle()
        let originalTabID = viewModel.activeContextID

        viewModel.duplicateActiveContext()
        await settle()
        let duplicateTabID = viewModel.activeContextID
        XCTAssertNotEqual(duplicateTabID, originalTabID)
        XCTAssertEqual(viewModel.selectedTable, client.users)
        XCTAssertFalse(viewModel.canGoToPreviousTable, "the duplicate shows the same table, so no entry is created")

        viewModel.select(table: client.auditEvents)
        await settle()
        viewModel.goToPreviousTable()
        await settle()
        XCTAssertEqual(viewModel.activeContextID, duplicateTabID)
        XCTAssertEqual(viewModel.selectedTable, client.users)
        XCTAssertEqual(client.browseRecorder.count, 4, "the duplicate fetched its own unfiltered snapshot; the jump restores it without refetching")
    }

    func testSelectingANewTableAfterGoingBackClearsForwardHistory() async {
        let (viewModel, client) = makeViewModel()
        viewModel.select(database: client.tenantA)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        viewModel.select(table: client.tenantUsers)
        await settle()
        viewModel.goToPreviousTable()
        await settle()
        XCTAssertTrue(viewModel.canGoToNextTable)

        viewModel.select(table: client.auditEvents)
        await settle()

        XCTAssertFalse(viewModel.canGoToNextTable, "a new branch discards the stale forward entry")
        viewModel.goToNextTable()
        await settle()
        XCTAssertEqual(viewModel.selectedTable, client.auditEvents)
    }
}
