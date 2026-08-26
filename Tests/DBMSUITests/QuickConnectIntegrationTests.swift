@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

private final class QuickConnectFixtureClient: ExplorerClient, @unchecked Sendable {
    let profile = ExplorerProfile(
        id: "cluster-a", name: "Production", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required, folder: "prod"
    )
    let database = ExplorerDatabase(profileID: "cluster-a", name: "tenant_a")
    let events: ExplorerTable
    let users: ExplorerTable
    private let lock = NSLock()
    private var storedQuickConnects: [ExplorerRecentQuickConnect] = []
    private(set) var browseRequests: [ExplorerTableBrowseRequest] = []
    private(set) var recordedDestinations: [ExplorerRecentQuickConnect] = []

    init() {
        events = ExplorerTable(database: database, name: "events")
        users = ExplorerTable(database: database, name: "users")
    }

    func seed(_ destination: ExplorerRecentQuickConnect) {
        lock.withLock { storedQuickConnects = [destination] }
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
        .init(items: [database], hasMore: false)
    }

    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        database == self.database.name ? self.database : nil
    }

    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [events, users], hasMore: false)
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        lock.withLock { browseRequests.append(request) }
        return ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true)],
            rows: [["1"]],
            offset: request.offset,
            hasMore: false
        )
    }

    func recentQuickConnects() async throws -> [ExplorerRecentQuickConnect] {
        lock.withLock { storedQuickConnects }
    }

    func recordRecentQuickConnect(profileID: String, database: String, table: String) async throws {
        let destination = ExplorerRecentQuickConnect(
            profileID: profileID,
            databaseName: database,
            tableName: table
        )
        lock.withLock {
            recordedDestinations.append(destination)
            storedQuickConnects.removeAll { $0.profileID == profileID && $0.databaseName == database }
            storedQuickConnects.insert(destination, at: 0)
        }
    }
}

@MainActor
final class QuickConnectIntegrationTests: XCTestCase {
    private func settle() async {
        for _ in 0..<30 { await Task.yield() }
    }

    func testUsingAnotherTableUpdatesOnePairAndPersistsLatestTable() async {
        let client = QuickConnectFixtureClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        await settle()
        viewModel.select(database: client.database)
        await settle()

        viewModel.select(table: client.events)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        await viewModel.flushPendingSaves()

        XCTAssertEqual(viewModel.quickConnects, [
            RecentQuickConnect(profileID: client.profile.id, databaseName: client.database.name, tableName: client.users.name)
        ])
        XCTAssertEqual(client.recordedDestinations.last?.tableName, client.users.name)
    }

    func testOpeningTileRoutesThroughProfileDatabaseAndTableWithFreshControls() async {
        let client = QuickConnectFixtureClient()
        client.seed(ExplorerRecentQuickConnect(
            profileID: client.profile.id,
            databaseName: client.database.name,
            tableName: client.events.name
        ))
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        await viewModel.loadQuickConnects()
        let destination = viewModel.quickConnects[0]

        viewModel.select(profile: client.profile)
        await settle()
        viewModel.select(database: client.database)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        viewModel.setSortColumn("id")
        viewModel.setSortDirection(.descending)
        await settle()

        await viewModel.openQuickConnect(destination)
        await settle()

        XCTAssertEqual(viewModel.selectedProfileID, client.profile.id)
        XCTAssertEqual(viewModel.selectedDatabase, client.database)
        XCTAssertEqual(viewModel.selectedTable, client.events)
        XCTAssertEqual(viewModel.sortColumn, "")
        XCTAssertTrue(viewModel.activeBrowseRequest.filters.isEmpty)
        XCTAssertNil(viewModel.activeBrowseRequest.sort)
        XCTAssertEqual(client.browseRequests.last?.filters, [])
    }

    func testMissingTableReportsActionableFailureWithoutInventingASelection() async {
        let client = QuickConnectFixtureClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()

        let missing = RecentQuickConnect(
            profileID: client.profile.id,
            databaseName: client.database.name,
            tableName: "deleted_table"
        )
        await viewModel.openQuickConnect(missing)

        guard case let .failed(message) = viewModel.quickConnectState else {
            return XCTFail("missing quick-connect target should fail explicitly")
        }
        XCTAssertTrue(message.contains("deleted_table"))
        XCTAssertNil(viewModel.selectedTable)
    }
}
