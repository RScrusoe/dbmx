@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// Serves two databases in one cluster and one database in a second cluster.
/// Table names per database are the only variable, so each test controls the
/// reopen outcome through which names exist where.
private final class DatabaseSwitchFakeClient: ExplorerClient, @unchecked Sendable {
    static let snapshotGeneration: UInt64 = 9_002

    let cluster = ExplorerProfile(
        id: "profile-cluster", name: "Cluster", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let otherCluster = ExplorerProfile(
        id: "profile-other", name: "Other", host: "other.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let tenantA = ExplorerDatabase(profileID: "profile-cluster", name: "tenant_a")
    let tenantB = ExplorerDatabase(profileID: "profile-cluster", name: "tenant_b")
    let elsewhere = ExplorerDatabase(profileID: "profile-other", name: "tenant_a")

    private let tableNames: [String: [String]] = [
        "tenant_a": ["users", "orders"],
        "tenant_b": ["users", "invoices"],
    ]
    /// Delays one database's table list so a test can act before it lands.
    private let delayedDatabaseName: String?

    init(delayedDatabaseName: String? = nil) {
        self.delayedDatabaseName = delayedDatabaseName
    }

    func profiles() async throws -> [ExplorerProfile] { [cluster, otherCluster] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { cluster }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [tenantA, tenantB].filter { $0.profileID == profileID }, hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        [tenantA, tenantB, elsewhere].first { $0.profileID == profileID && $0.name == database }
    }
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        if database.name == delayedDatabaseName {
            try await Task.sleep(for: .milliseconds(150))
        }
        let names = tableNames[database.name] ?? []
        return .init(items: names.map { ExplorerTable(database: database, name: $0) }, hasMore: false)
    }

    private func snapshot(table: ExplorerTable, request: ExplorerTableBrowseRequest) -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")],
            rows: [["1"], ["2"]],
            offset: request.offset,
            hasMore: false,
            schemaGeneration: Self.snapshotGeneration
        )
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        snapshot(table: table, request: request)
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        snapshot(table: table, request: request)
    }

    func probeTableSession(
        sessionID: String,
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> UInt64? {
        Self.snapshotGeneration
    }

    func estimateRowCount(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> ExplorerRowCount {
        ExplorerRowCount(value: 2, isExact: false)
    }

    func clearTableSession(sessionID: String) async throws {}
}

@MainActor
final class TableReopenOnDatabaseSwitchTests: XCTestCase {
    private func settle() async {
        for _ in 0..<20 { await Task.yield() }
        try? await Task.sleep(for: .milliseconds(20))
    }

    private func waitUntilTablesLoaded(_ viewModel: ExplorerViewModel) async {
        let deadline = ContinuousClock.now + .seconds(2)
        while ContinuousClock.now < deadline {
            if case .loaded = viewModel.tablesState { return }
            try? await Task.sleep(for: .milliseconds(5))
        }
        XCTFail("table catalog did not load")
    }

    private func openTable(
        _ name: String,
        in database: ExplorerDatabase,
        viewModel: ExplorerViewModel
    ) async {
        viewModel.select(database: database)
        await settle()
        viewModel.select(table: ExplorerTable(database: database, name: name))
        await settle()
    }

    func testSwitchingDatabaseInSameClusterReopensSameNamedTable() async {
        let client = DatabaseSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        await openTable("users", in: client.tenantA, viewModel: viewModel)

        viewModel.select(database: client.tenantB)
        await settle()

        XCTAssertEqual(viewModel.selectedTable, ExplorerTable(database: client.tenantB, name: "users"))
    }

    func testFiltersAndSortDoNotCarryAcrossDatabaseSwitch() async {
        let client = DatabaseSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        await openTable("users", in: client.tenantA, viewModel: viewModel)
        viewModel.applyDatabaseSort(column: "id", direction: .ascending)
        viewModel.addFilterRow()
        guard let row = viewModel.filterRows.first else {
            return XCTFail("expected a filter row to exist before the switch")
        }
        viewModel.setFilterRowColumn(row.id, column: "id")
        viewModel.setFilterRowValue(row.id, value: "1")
        await settle()
        XCTAssertEqual(viewModel.sortColumn, "id")
        XCTAssertFalse(viewModel.filterRows.isEmpty)

        viewModel.select(database: client.tenantB)
        await settle()

        XCTAssertEqual(viewModel.selectedTable, ExplorerTable(database: client.tenantB, name: "users"))
        XCTAssertEqual(viewModel.sortColumn, "")
        // A freshly loaded table seeds a blank default row; the typed value must not survive.
        XCTAssertTrue(viewModel.filterRows.allSatisfy { $0.value.isEmpty })
    }

    func testTableMissingFromNewDatabaseStaysClosed() async {
        let client = DatabaseSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        await openTable("orders", in: client.tenantA, viewModel: viewModel)

        viewModel.select(database: client.tenantB)
        await settle()

        XCTAssertNil(viewModel.selectedTable)
        XCTAssertEqual(viewModel.selectedDatabase, client.tenantB)
    }

    func testSwitchingToAnotherClusterDoesNotReopenTable() async {
        let client = DatabaseSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        await openTable("users", in: client.tenantA, viewModel: viewModel)

        viewModel.select(database: client.elsewhere)
        await settle()

        XCTAssertNil(viewModel.selectedTable)
        XCTAssertEqual(viewModel.selectedDatabase, client.elsewhere)
    }

    func testExplicitTablePickBeforeCatalogLoadsWins() async {
        let client = DatabaseSwitchFakeClient(delayedDatabaseName: "tenant_b")
        let viewModel = ExplorerViewModel(client: client)
        await openTable("users", in: client.tenantA, viewModel: viewModel)

        viewModel.select(database: client.tenantB)
        viewModel.select(table: ExplorerTable(database: client.tenantB, name: "invoices"))
        await waitUntilTablesLoaded(viewModel)
        await settle()

        XCTAssertEqual(viewModel.selectedTable, ExplorerTable(database: client.tenantB, name: "invoices"))
    }

    /// Quick connect clears the outgoing table before switching databases, so it
    /// opens its named destination and never takes the same-named reopen path.
    func testQuickConnectToSiblingDatabaseOpensRequestedTable() async {
        let client = DatabaseSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.cluster)
        await settle()
        await openTable("users", in: client.tenantA, viewModel: viewModel)

        await viewModel.openQuickConnect(
            RecentQuickConnect(profileID: client.cluster.id, databaseName: client.tenantB.name, tableName: "invoices")
        )
        await settle()

        XCTAssertEqual(viewModel.selectedTable, ExplorerTable(database: client.tenantB, name: "invoices"))
    }

    /// A quick connect to a table that does not exist must leave no table open,
    /// even though the sibling database has a same-named `users` to fall back on.
    func testFailedQuickConnectLeavesNoTableOpened() async {
        let client = DatabaseSwitchFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.cluster)
        await settle()
        await openTable("users", in: client.tenantA, viewModel: viewModel)

        await viewModel.openQuickConnect(
            RecentQuickConnect(profileID: client.cluster.id, databaseName: client.tenantB.name, tableName: "missing")
        )
        await settle()

        XCTAssertNil(viewModel.selectedTable)
    }
}
