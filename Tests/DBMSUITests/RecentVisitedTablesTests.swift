import XCTest
@testable import DBMSUI
import DBMSFFI

/// Fake client with a lock-guarded visited-tables store behind the new
/// client surface, plus the minimal catalog/browse path table opens need.
final class RecentVisitedFakeClient: ExplorerClient, @unchecked Sendable {
    let profile = ExplorerProfile(
        id: "profile-p", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let archive = ExplorerProfile(
        id: "profile-a", name: "Archive", host: "archive.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    var database: ExplorerDatabase { ExplorerDatabase(profileID: profile.id, name: "billing") }
    var archiveDatabase: ExplorerDatabase { ExplorerDatabase(profileID: archive.id, name: "ledger") }

    private let lock = NSLock()
    private var storedVisited: [ExplorerRecentVisitedTable] = []
    private var storedRecordCalls = 0
    private var lastSessionRequests: [String: ExplorerTableBrowseRequest] = [:]

    var visited: [ExplorerRecentVisitedTable] { lock.withLock { storedVisited } }
    var recordCalls: Int { lock.withLock { storedRecordCalls } }

    func seedVisited(_ entries: [ExplorerRecentVisitedTable]) {
        lock.withLock { storedVisited = entries }
    }

    func profiles() async throws -> [ExplorerProfile] { [profile, archive] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(profileID: String, query: String, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [database], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
    func recentVisitedTables() async throws -> [ExplorerRecentVisitedTable] { visited }
    func recordRecentVisitedTable(profileID: String, database: String, table: String) async throws {
        lock.withLock {
            storedRecordCalls += 1
            storedVisited.removeAll { $0.profileID == profileID && $0.databaseName == database && $0.tableName == table }
            storedVisited.insert(
                ExplorerRecentVisitedTable(profileID: profileID, databaseName: database, tableName: table),
                at: 0
            )
            if storedVisited.count > 50 { storedVisited.removeLast(storedVisited.count - 50) }
        }
    }
    func tables(in database: ExplorerDatabase, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerTable> {
        let names = database.name == archiveDatabase.name ? ["invoices"] : ["users", "events"]
        return .init(items: names.map { ExplorerTable(database: database, name: $0) }, hasMore: false)
    }
    func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) async throws -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")],
            rows: [["1"]],
            offset: request.offset,
            hasMore: false
        )
    }

    /// Records the request like a tab-scoped engine session so revisits
    /// restore it, mirroring the production session cache.
    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        lock.withLock { lastSessionRequests[table.id] = request }
        return try await browse(table: table, request: request, refresh: refresh)
    }

    func restoreTableSession(sessionID: String, table: ExplorerTable) async throws -> ExplorerTableSessionState? {
        guard let request = lock.withLock({ lastSessionRequests[table.id] }) else { return nil }
        let snapshot = try await browse(table: table, request: request, refresh: false)
        return ExplorerTableSessionState(request: request, snapshot: snapshot)
    }
}

@MainActor
final class RecentVisitedTablesTests: XCTestCase {
    private func makeVisited(_ profileID: String, _ database: String, _ table: String) -> RecentVisitedTable {
        RecentVisitedTable(profileID: profileID, databaseName: database, tableName: table)
    }

    // MARK: Snapshot LRU semantics

    func testSnapshotPromotesDeduplicatesAndCapsAtFifty() {
        var snapshot = RecentVisitedTableSnapshot(entries: [])
        for index in 0..<55 {
            snapshot.promote(makeVisited("p", "db", "table_\(index)"))
        }
        XCTAssertEqual(snapshot.entries.count, 50)
        XCTAssertEqual(snapshot.entries.first?.tableName, "table_54")
        XCTAssertFalse(snapshot.entries.contains { $0.tableName == "table_0" })

        snapshot.promote(makeVisited("p", "db", "table_10"))
        XCTAssertEqual(snapshot.entries.count, 50)
        XCTAssertEqual(snapshot.entries.first?.tableName, "table_10")
        XCTAssertEqual(snapshot.entries.filter { $0.tableName == "table_10" }.count, 1)
    }

    func testSnapshotKeepsDistinctTablesInTheSameDatabase() {
        var snapshot = RecentVisitedTableSnapshot(entries: [])
        snapshot.promote(makeVisited("p", "db", "users"))
        snapshot.promote(makeVisited("p", "db", "events"))
        XCTAssertEqual(snapshot.entries.map(\.tableName), ["events", "users"])
    }

    // MARK: Recording

    private func makeViewModel(client: RecentVisitedFakeClient) async -> ExplorerViewModel {
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        return viewModel
    }

    private func openFirstTable(in viewModel: ExplorerViewModel) async {
        guard let table = viewModel.filteredTables.first else {
            XCTFail("expected a loaded table catalog")
            return
        }
        viewModel.select(table: table)
        try? await Task.sleep(for: .milliseconds(100))
    }

    func testSelectingTableRecordsVisitedTriple() async {
        let client = RecentVisitedFakeClient()
        let viewModel = await makeViewModel(client: client)
        await openFirstTable(in: viewModel)

        XCTAssertEqual(viewModel.recentVisitedTables.count, 1)
        XCTAssertEqual(viewModel.recentVisitedTables.first?.tableName, "users")
        XCTAssertEqual(client.recordCalls, 1)
        XCTAssertEqual(client.visited.first?.tableName, "users")
    }

    func testRevisitingPromotesWithoutDuplicating() async {
        let client = RecentVisitedFakeClient()
        let viewModel = await makeViewModel(client: client)
        let tables = viewModel.filteredTables
        guard tables.count >= 2 else { XCTFail("expected two tables"); return }

        viewModel.select(table: tables[0])
        try? await Task.sleep(for: .milliseconds(50))
        viewModel.select(table: tables[1])
        try? await Task.sleep(for: .milliseconds(50))
        viewModel.select(table: tables[0])
        try? await Task.sleep(for: .milliseconds(100))

        XCTAssertEqual(viewModel.recentVisitedTables.map(\.tableName), ["users", "events"])
    }

    func testLoadRestoresDurableEntries() async {
        let client = RecentVisitedFakeClient()
        client.seedVisited([
            ExplorerRecentVisitedTable(profileID: "profile-p", databaseName: "billing", tableName: "users"),
            ExplorerRecentVisitedTable(profileID: "profile-a", databaseName: "ledger", tableName: "invoices"),
        ])
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        await viewModel.loadRecentVisitedTables()

        XCTAssertEqual(
            viewModel.recentVisitedTables.map(\.tableName),
            ["users", "invoices"]
        )
    }

    func testStaleProfilesAreHidden() async {
        let client = RecentVisitedFakeClient()
        client.seedVisited([
            ExplorerRecentVisitedTable(profileID: "profile-gone", databaseName: "billing", tableName: "users"),
        ])
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        await viewModel.loadRecentVisitedTables()

        XCTAssertTrue(viewModel.availableRecentVisitedTables.isEmpty)
    }

    func testProfileDeletePrunesVisitedEntries() async {
        let client = RecentVisitedFakeClient()
        let viewModel = await makeViewModel(client: client)
        await openFirstTable(in: viewModel)
        XCTAssertFalse(viewModel.recentVisitedTables.isEmpty)

        await viewModel.delete(profile: client.profile)
        XCTAssertTrue(viewModel.recentVisitedTables.isEmpty)
    }

    // MARK: Palette route

    private func enterRecentTables(in viewModel: ExplorerViewModel) {
        viewModel.showCommandPalette()
        guard let action = viewModel.commandPaletteResults.items.first(where: { $0.id == "action:recentTables" }) else {
            XCTFail("expected a Recent Tables action in the default layer")
            return
        }
        viewModel.selectCommandPaletteItem(action)
        XCTAssertEqual(viewModel.commandPaletteLayer, .recentTables)
    }

    func testRecentTablesLayerListsNewestFirstWithProfileSubtitles() async {
        let client = RecentVisitedFakeClient()
        client.seedVisited([
            ExplorerRecentVisitedTable(profileID: "profile-a", databaseName: "ledger", tableName: "invoices"),
            ExplorerRecentVisitedTable(profileID: "profile-p", databaseName: "billing", tableName: "users"),
        ])
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        await viewModel.loadRecentVisitedTables()
        enterRecentTables(in: viewModel)

        let items = viewModel.commandPaletteResults.items
        XCTAssertEqual(items.map(\.title), ["invoices", "users"])
        XCTAssertEqual(items.first?.subtitle, "Archive · ledger")
    }

    func testRecentTablesLayerFiltersAcrossTableDatabaseAndProfile() async {
        let client = RecentVisitedFakeClient()
        client.seedVisited([
            ExplorerRecentVisitedTable(profileID: "profile-a", databaseName: "ledger", tableName: "invoices"),
            ExplorerRecentVisitedTable(profileID: "profile-p", databaseName: "billing", tableName: "users"),
        ])
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        await viewModel.loadRecentVisitedTables()
        enterRecentTables(in: viewModel)

        viewModel.setCommandPaletteText("bill")
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["users"])

        viewModel.setCommandPaletteText("arch")
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["invoices"])

        viewModel.setCommandPaletteText("invo")
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["invoices"])
    }

    func testRecentSelectionOpensNewTabLeavingActiveTabUntouched() async {
        let client = RecentVisitedFakeClient()
        let viewModel = await makeViewModel(client: client)
        await openFirstTable(in: viewModel)
        let firstContextID = viewModel.activeContextID
        let firstTable = viewModel.selectedTable

        client.seedVisited([
            ExplorerRecentVisitedTable(profileID: "profile-a", databaseName: "ledger", tableName: "invoices"),
        ])
        await viewModel.loadRecentVisitedTables()
        enterRecentTables(in: viewModel)

        guard let picked = viewModel.commandPaletteResults.items.first else {
            XCTFail("expected a recent table")
            return
        }
        viewModel.selectCommandPaletteItem(picked)
        try? await Task.sleep(for: .milliseconds(100))

        XCTAssertFalse(viewModel.isCommandPalettePresented)
        XCTAssertEqual(viewModel.contexts.count, 2)
        XCTAssertNotEqual(viewModel.activeContextID, firstContextID)
        XCTAssertEqual(viewModel.selectedTable?.name, "invoices")
        XCTAssertEqual(
            viewModel.contexts.first(where: { $0.id == firstContextID })?.selectedTable,
            firstTable
        )
    }

    func testRecentTablesLayerShowsEmptyStateWithoutProfiles() async {
        let client = RecentVisitedFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.showCommandPalette()
        guard let action = viewModel.commandPaletteResults.items.first(where: { $0.id == "action:recentTables" }) else {
            XCTFail("Recent Tables must be reachable with no profile selected")
            return
        }
        viewModel.selectCommandPaletteItem(action)
        XCTAssertTrue(viewModel.commandPaletteResults.items.isEmpty)
    }
}
