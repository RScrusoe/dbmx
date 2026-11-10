@testable import DBMSUI
import AppKit
import DBMSFFI
import Foundation
import XCTest

private struct FakeExplorerClient: ExplorerClient {
    let savedProfile: ExplorerProfile
    let database: ExplorerDatabase
    let table: ExplorerTable
    let availableTables: [ExplorerTable]
    let browseRecorder: BrowseRequestRecorder
    let browseRefreshRecorder: BooleanRequestRecorder
    let tableLoadRecorder: BooleanRequestRecorder
    let recentDatabaseNames: [String]
    let recentDatabaseRecorder: StringPairRecorder
    let cachedDatabaseCatalog: ExplorerCatalogResult<ExplorerDatabase>?
    let databaseLoadFails: Bool
    let sessionCache: TableSessionRecorder?
    let browseRows: [[String]]?
    let truncatedColumn: Int?

    init(
        savedProfile: ExplorerProfile,
        database: ExplorerDatabase,
        table: ExplorerTable,
        availableTables: [ExplorerTable],
        browseRecorder: BrowseRequestRecorder,
        browseRefreshRecorder: BooleanRequestRecorder = BooleanRequestRecorder(),
        tableLoadRecorder: BooleanRequestRecorder = BooleanRequestRecorder(),
        recentDatabaseNames: [String] = [],
        recentDatabaseRecorder: StringPairRecorder = StringPairRecorder(),
        cachedDatabaseCatalog: ExplorerCatalogResult<ExplorerDatabase>? = nil,
        databaseLoadFails: Bool = false,
        sessionCache: TableSessionRecorder? = nil,
        browseRows: [[String]]? = nil,
        truncatedColumn: Int? = nil
    ) {
        self.savedProfile = savedProfile
        self.database = database
        self.table = table
        self.availableTables = availableTables
        self.browseRecorder = browseRecorder
        self.browseRefreshRecorder = browseRefreshRecorder
        self.tableLoadRecorder = tableLoadRecorder
        self.recentDatabaseNames = recentDatabaseNames
        self.recentDatabaseRecorder = recentDatabaseRecorder
        self.cachedDatabaseCatalog = cachedDatabaseCatalog
        self.databaseLoadFails = databaseLoadFails
        self.sessionCache = sessionCache
        self.browseRows = browseRows
        self.truncatedColumn = truncatedColumn
    }

    func profiles() async throws -> [ExplorerProfile] { [savedProfile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { savedProfile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        if databaseLoadFails {
            throw ExplorerClientError.connection(message: "Cluster unavailable")
        }
        return .init(items: [database], hasMore: false)
    }
    func cachedDatabases(
        profileID: String,
        query: String
    ) -> ExplorerCatalogResult<ExplorerDatabase>? {
        cachedDatabaseCatalog
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
    func recentDatabases(profileID: String) async throws -> [String] { recentDatabaseNames }
    func recordRecentDatabase(profileID: String, database: String) async throws {
        recentDatabaseRecorder.append(profileID, database)
    }
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        tableLoadRecorder.append(refresh)
        return .init(items: availableTables, hasMore: false)
    }
    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        browseRecorder.append(request)
        browseRefreshRecorder.append(refresh)
        if let rows = browseRows {
            var cells = rows.map { $0.map { ExplorerTableCell.text($0, truncated: false) } }
            if let truncated = truncatedColumn {
                for row in cells.indices where cells[row].indices.contains(truncated) {
                    if case let .text(value, _) = cells[row][truncated] {
                        cells[row][truncated] = .text(value, truncated: true)
                    }
                }
            }
            return ExplorerTableSnapshot(
                table: table,
                columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
                cells: cells,
                offset: request.offset,
                hasMore: request.offset == 0
            )
        }
        return ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [[String(request.offset + 1)]],
            offset: request.offset,
            hasMore: request.offset == 0
        )
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        if !refresh, let cached = sessionCache?.value(sessionID: sessionID, table: table), cached.request == request {
            return cached.snapshot
        }
        let snapshot = try await browse(table: table, request: request, refresh: refresh)
        sessionCache?.store(
            ExplorerTableSessionState(request: request, snapshot: snapshot),
            sessionID: sessionID,
            table: table
        )
        return snapshot
    }

    func restoreTableSession(
        sessionID: String,
        table: ExplorerTable
    ) async throws -> ExplorerTableSessionState? {
        sessionCache?.value(sessionID: sessionID, table: table)
    }

    func clearTableSession(sessionID: String) async throws {
        sessionCache?.clear(sessionID: sessionID)
    }

    func overview(table: ExplorerTable) async throws -> ExplorerTableOverview {
        ExplorerTableOverview(
            table: table,
            columns: [
                ExplorerColumn(
                    name: "id",
                    type: "BIGINT",
                    isNullable: false,
                    isPrimaryKey: true,
                    columnKey: "PRI",
                    isAutoIncrement: true
                ),
                ExplorerColumn(name: "email", type: "VARCHAR(255)", isNullable: false)
            ],
            indexes: [
                ExplorerTableIndex(
                    name: "PRIMARY",
                    columns: ["id"],
                    isUnique: true,
                    isPrimary: true,
                    indexType: "BTREE"
                )
            ],
            stats: ExplorerTableStats(
                engine: "InnoDB",
                collation: "utf8mb4_0900_ai_ci",
                estimatedRows: 42,
                dataLength: 4_096,
                indexLength: 1_024
            )
        )
    }

    func createTableSQL(table: ExplorerTable) async throws -> String {
        "CREATE TABLE `\(table.name)` (`id` BIGINT NOT NULL);\n"
    }
}

private final class TableSessionRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var states: [String: ExplorerTableSessionState] = [:]

    func value(sessionID: String, table: ExplorerTable) -> ExplorerTableSessionState? {
        lock.withLock { states[Self.key(sessionID: sessionID, table: table)] }
    }

    func store(_ state: ExplorerTableSessionState, sessionID: String, table: ExplorerTable) {
        lock.withLock { states[Self.key(sessionID: sessionID, table: table)] = state }
    }

    func clear(sessionID: String) {
        lock.withLock { states = states.filter { !$0.key.hasPrefix("\(sessionID):") } }
    }

    private static func key(sessionID: String, table: ExplorerTable) -> String {
        "\(sessionID):\(table.id)"
    }
}

private final class BooleanRequestRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [Bool] = []
    func append(_ value: Bool) { lock.withLock { values.append(value) } }
    var all: [Bool] { lock.withLock { values } }
}

private final class StringPairRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [(String, String)] = []
    func append(_ first: String, _ second: String) { lock.withLock { values.append((first, second)) } }
    var all: [(String, String)] { lock.withLock { values } }
}

private final class BrowseRequestRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [ExplorerTableBrowseRequest] = []

    func append(_ value: ExplorerTableBrowseRequest) {
        lock.withLock { values.append(value) }
    }

    var last: ExplorerTableBrowseRequest? {
        lock.withLock { values.last }
    }

    var all: [ExplorerTableBrowseRequest] {
        lock.withLock { values }
    }
}

private final class CellUpdateRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var storedSessionID: String?
    private var storedCommand: ExplorerCellUpdate?

    func record(sessionID: String, command: ExplorerCellUpdate) {
        lock.withLock {
            storedSessionID = sessionID
            storedCommand = command
        }
    }

    var sessionID: String? { lock.withLock { storedSessionID } }
    var command: ExplorerCellUpdate? { lock.withLock { storedCommand } }
}

private final class RowDeleteRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var storedSessionID: String?
    private var storedCommand: ExplorerRowDelete?

    func record(sessionID: String, command: ExplorerRowDelete) {
        lock.withLock {
            storedSessionID = sessionID
            storedCommand = command
        }
    }

    var sessionID: String? { lock.withLock { storedSessionID } }
    var command: ExplorerRowDelete? { lock.withLock { storedCommand } }
}

private final class CellReadRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var storedSessionID: String?
    private var storedTargetColumn: String?
    private var storedPrimaryKeyValues: [ExplorerPrimaryKeyValue]?

    func record(
        sessionID: String,
        targetColumn: String,
        primaryKeyValues: [ExplorerPrimaryKeyValue]
    ) {
        lock.withLock {
            storedSessionID = sessionID
            storedTargetColumn = targetColumn
            storedPrimaryKeyValues = primaryKeyValues
        }
    }

    var sessionID: String? { lock.withLock { storedSessionID } }
    var targetColumn: String? { lock.withLock { storedTargetColumn } }
    var primaryKeyValues: [ExplorerPrimaryKeyValue]? { lock.withLock { storedPrimaryKeyValues } }
}

private final class FailingFirstBrowseClient: ExplorerClient, @unchecked Sendable {
    let profile: ExplorerProfile
    let database: ExplorerDatabase
    let table: ExplorerTable
    let browseRecorder = BrowseRequestRecorder()
    private let lock = NSLock()
    // The test changes several controls after the first failed load. Keep
    // failing until the explicit retry so each control-driven request remains
    // observable without a successful snapshot masking the failure.
    private var remainingFailures = 5

    init() {
        profile = ExplorerProfile(
            id: "profile-a", name: "Staging", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required
        )
        database = ExplorerDatabase(profileID: profile.id, name: "tenant_a")
        table = ExplorerTable(database: database, name: "users")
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
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [table], hasMore: false)
    }
    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        browseRecorder.append(request)
        let failThisAttempt = lock.withLock {
            guard remainingFailures > 0 else { return false }
            remainingFailures -= 1
            return true
        }
        if failThisAttempt {
            throw ExplorerClientError.operation(message: "Temporary tunnel failure")
        }
        return ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"]],
            offset: request.offset,
            hasMore: false
        )
    }
}

/// Fails exactly the second browse (a non-refresh page turn that fails while
/// a page is displayed) and records every browse's refresh flag, so tests
/// can prove Retry always reaches the network instead of reusing the failed
/// attempt's refresh flag.
private final class SucceedThenFailNextPageClient: ExplorerClient, @unchecked Sendable {
    let profile: ExplorerProfile
    let database: ExplorerDatabase
    let table: ExplorerTable
    private let lock = NSLock()
    private var browseRefreshes: [Bool] = []
    private var browseCount = 0
    var refreshFlags: [Bool] { lock.withLock { browseRefreshes } }

    init() {
        profile = ExplorerProfile(
            id: "profile-a", name: "Staging", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required
        )
        database = ExplorerDatabase(profileID: profile.id, name: "tenant_a")
        table = ExplorerTable(database: database, name: "users")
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
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [table], hasMore: false)
    }
    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        let attempt = lock.withLock {
            browseCount += 1
            browseRefreshes.append(refresh)
            return browseCount
        }
        if attempt == 2 {
            throw ExplorerClientError.connection(message: "The database connection failed while loading this table.")
        }
        return ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"]],
            offset: request.offset,
            hasMore: true
        )
    }
}

private struct DefaultOutsideCatalogClient: ExplorerClient {
    let profile: ExplorerProfile
    let defaultDatabase: ExplorerDatabase

    func profiles() async throws -> [ExplorerProfile] { [profile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [ExplorerDatabase(profileID: profileID, name: "first_result")], hasMore: true)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        database == defaultDatabase.name ? defaultDatabase : nil
    }
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [], hasMore: false)
    }
    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        fatalError("not used")
    }
}

@MainActor
final class ExplorerViewModelTests: XCTestCase {
    private func makeClient(
        sessionCache: TableSessionRecorder? = nil,
        browseRows: [[String]]? = nil,
        truncatedColumn: Int? = nil
    ) -> FakeExplorerClient {
        let profile = ExplorerProfile(
            id: "profile-a", name: "Staging", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required
        )
        let database = ExplorerDatabase(profileID: profile.id, name: "tenant_a")
        return FakeExplorerClient(
            savedProfile: profile,
            database: database,
            table: ExplorerTable(database: database, name: "users"),
            availableTables: [
                ExplorerTable(database: database, name: "tenant_users"),
                ExplorerTable(database: database, name: "audit_events"),
                ExplorerTable(database: database, name: "users")
            ],
            browseRecorder: BrowseRequestRecorder(),
            sessionCache: sessionCache,
            browseRows: browseRows,
            truncatedColumn: truncatedColumn
        )
    }

    func testInvalidProfileDoesNotCallSave() async {
        let viewModel = ExplorerViewModel(client: makeClient())
        viewModel.profileDraft = ExplorerProfileDraft(name: "", host: "", port: "bad")

        await viewModel.saveProfile()

        XCTAssertEqual(viewModel.profileActionState, .failed("Enter a profile name."))
    }

    func testWarmDatabaseCatalogIsAppliedSynchronously() async {
        let profile = ExplorerProfile(
            id: "warm-profile", name: "Warm", host: "127.0.0.1", port: 10009,
            username: "", accessMode: .readOnly, tlsMode: .disabled
        )
        let database = ExplorerDatabase(profileID: profile.id, name: "tenant_a")
        let client = FakeExplorerClient(
            savedProfile: profile,
            database: database,
            table: ExplorerTable(database: database, name: "users"),
            availableTables: [],
            browseRecorder: BrowseRequestRecorder(),
            cachedDatabaseCatalog: .init(items: [database], hasMore: false)
        )
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(profile: profile)

        XCTAssertEqual(viewModel.databasesState, .loaded([database]))
        XCTAssertFalse(viewModel.databaseCatalogHasMore)
        XCTAssertEqual(viewModel.connectionStatus, .disconnected)

        viewModel.select(database: database)
        await settle()
        XCTAssertEqual(viewModel.connectionStatus, .disconnected)

        viewModel.loadTables(in: database, refresh: true)
        await settle()

        XCTAssertEqual(viewModel.connectionStatus, .connected)
    }

    func testFailedDatabaseLoadShowsDisconnectedStatus() async {
        let client = makeClient()
        let failingClient = FakeExplorerClient(
            savedProfile: client.savedProfile,
            database: client.database,
            table: client.table,
            availableTables: client.availableTables,
            browseRecorder: client.browseRecorder,
            databaseLoadFails: true
        )
        let viewModel = ExplorerViewModel(client: failingClient)

        viewModel.select(profile: failingClient.savedProfile)
        await settle()

        XCTAssertEqual(viewModel.connectionStatus, .disconnected)
        guard case .failed = viewModel.databasesState else {
            return XCTFail("Expected the database catalog load to fail")
        }
    }

    func testSavingProfileReloadsAndSelectsProfile() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.profileDraft = ExplorerProfileDraft(
            name: "Staging", host: "db.example.test", username: "reader", password: "fixture-password"
        )

        await viewModel.saveProfile()

        XCTAssertEqual(viewModel.selectedProfileID, client.savedProfile.id)
        XCTAssertEqual(viewModel.profiles, [client.savedProfile])
        XCTAssertEqual(viewModel.profileActionState, .succeeded("Saved Staging."))
    }

    func testSavingSelectedProfileClearsBrowseContextBeforeReloadingIt() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        await settle()
        viewModel.select(table: client.table)
        await settle()
        viewModel.setBrowsePageSize(.fifty)
        viewModel.setSortColumn("id")
        viewModel.setFilterColumn("id")
        viewModel.setFilterValue("42")
        viewModel.applyFilter()
        await settle()

        viewModel.profileDraft = ExplorerProfileDraft(profile: client.savedProfile)
        await viewModel.saveProfile()

        XCTAssertEqual(viewModel.selectedProfileID, client.savedProfile.id)
        XCTAssertNil(viewModel.selectedTable)
        XCTAssertEqual(viewModel.tableState, .idle)
        XCTAssertEqual(viewModel.browsePageSize, .twentyFive)

        XCTAssertEqual(viewModel.sortColumn, "")
        XCTAssertEqual(viewModel.filterColumn, "")
        XCTAssertNil(viewModel.activeBrowseRequest.filter)
    }

    func testDefaultDatabaseOutsideBoundedCatalogIsResolvedButRequiresExplicitChoice() async {
        let profile = ExplorerProfile(
            id: "profile-a", name: "Staging", host: "127.0.0.1", port: 3306,
            username: "", accessMode: .readOnly, tlsMode: .disabled,
            defaultDatabase: "tenant_beyond_catalog"
        )
        let defaultDatabase = ExplorerDatabase(profileID: profile.id, name: "tenant_beyond_catalog")
        let viewModel = ExplorerViewModel(client: DefaultOutsideCatalogClient(
            profile: profile,
            defaultDatabase: defaultDatabase
        ))

        await viewModel.loadProfiles()
        viewModel.select(profile: profile)
        await settle()

        XCTAssertNil(viewModel.selectedDatabase)
        XCTAssertTrue(viewModel.databaseCatalogHasMore)
        guard case let .loaded(databases) = viewModel.databasesState else {
            return XCTFail("Expected a loaded bounded catalog")
        }
        XCTAssertTrue(databases.contains(defaultDatabase))
    }

    func testSelectingTableLoadsBoundedFirstAndNextPage() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()
        XCTAssertEqual(viewModel.loadedSnapshot?.rows, [["1"]])
        XCTAssertEqual(viewModel.loadedSnapshot?.offset, 0)

        viewModel.nextPage()
        await settle()
        XCTAssertEqual(viewModel.loadedSnapshot?.rows, [["26"]])
        XCTAssertEqual(viewModel.loadedSnapshot?.offset, 25)
    }

    func testSwitchingTablesRestoresAppliedBrowseStateWithoutRefetchingReturnedTable() async {
        let sessionCache = TableSessionRecorder()
        let client = makeClient(sessionCache: sessionCache)
        let viewModel = ExplorerViewModel(client: client)
        let tableA = client.table
        let tableB = try! XCTUnwrap(client.availableTables.first(where: { $0 != tableA }))

        viewModel.select(table: tableA)
        await settle()
        viewModel.setSortColumn("id")
        viewModel.setSortDirection(.descending)
        await settle()
        viewModel.setFilterColumn("id")
        viewModel.setFilterOperator(.equal)
        viewModel.setFilterValue("42")
        viewModel.applyFilters()
        await settle()

        let appliedRequest = viewModel.activeBrowseRequest
        let browseCountBeforeSwitch = client.browseRecorder.all.count

        viewModel.select(table: tableB)
        await settle()
        XCTAssertEqual(viewModel.selectedTable, tableB)

        viewModel.select(table: tableA)
        await settle()

        XCTAssertEqual(viewModel.selectedTable, tableA)
        XCTAssertEqual(viewModel.activeBrowseRequest, appliedRequest)
        XCTAssertEqual(viewModel.sortColumn, "id")
        XCTAssertEqual(viewModel.sortDirection, .descending)
        XCTAssertEqual(viewModel.filterRows.filter { !$0.isEnabled }.count, 0)
        XCTAssertEqual(viewModel.filterRows.first?.value, "42")
        XCTAssertEqual(client.browseRecorder.all.count, browseCountBeforeSwitch + 1, "only table B should have fetched while table A was restored")

        viewModel.refreshTable()
        await settle()

        XCTAssertEqual(viewModel.activeBrowseRequest, appliedRequest)
        XCTAssertEqual(client.browseRefreshRecorder.all.last, true)
    }

    func testTableOverviewLoadsMetadataWithoutResettingBrowseControls() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()
        viewModel.setSortColumn("id")
        viewModel.setSortDirection(.descending)
        await settle()
        let browseRequestBeforeOverview = viewModel.activeBrowseRequest

        viewModel.loadTableOverview()
        await settle()

        guard case let .loaded(overview) = viewModel.tableOverviewState else {
            return XCTFail("Expected table overview metadata to load")
        }
        XCTAssertEqual(overview.table, client.table)
        XCTAssertEqual(overview.indexes.first?.name, "PRIMARY")
        XCTAssertEqual(overview.stats.engine, "InnoDB")
        XCTAssertEqual(overview.stats.totalSize, 5_120)
        XCTAssertEqual(viewModel.activeBrowseRequest, browseRequestBeforeOverview)
        XCTAssertEqual(viewModel.loadedSnapshot?.table, client.table)
    }

    func testCreateTableSQLUsesRequestedSidebarTableWithoutChangingBrowseState() async throws {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        let browseRequestBeforeCopy = viewModel.activeBrowseRequest
        let otherTable = ExplorerTable(database: client.database, name: "audit_events")

        let sql = try await viewModel.createTableSQL(for: otherTable)

        XCTAssertEqual(sql, "CREATE TABLE `audit_events` (`id` BIGINT NOT NULL);\n")
        XCTAssertEqual(viewModel.selectedTable, client.table)
        XCTAssertEqual(viewModel.activeBrowseRequest, browseRequestBeforeCopy)
    }

    func testCellUpdateUsesPrimaryKeyAndKeepsCurrentPageVisible() async {
        let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
        let table = ExplorerTable(database: database, name: "users")
        let snapshot = ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "email", type: "VARCHAR(255)", isNullable: false)
            ],
            rows: [["7", "old@example.test"]],
            offset: 25,
            hasMore: false
        )
        let recorder = CellUpdateRecorder()
        let client = GeneratedExplorerClient(operations: .init(
            profiles: { [] },
            save: { _ in throw ExplorerClientError.bindingsUnavailable },
            delete: { _ in },
            test: { _ in },
            searchDatabases: { _, _, _ in .init(items: [], hasMore: false) },
            resolveDatabase: { _, _ in nil },
            tables: { _, _ in .init(items: [], hasMore: false) },
            browse: { _, _, _ in snapshot },
            browseInSession: { _, _, _, _ in snapshot },
            updateCell: { _, sessionID, command in recorder.record(sessionID: sessionID, command: command) }
        ))
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: table)
        await settle()

        let didUpdate = await viewModel.updateCell(row: 0, column: 1, newValue: "new@example.test")
        XCTAssertTrue(didUpdate)
        XCTAssertEqual(recorder.sessionID, viewModel.activeContextID.uuidString)
        XCTAssertEqual(recorder.command, ExplorerCellUpdate(
            targetColumn: "email",
            primaryKeyValues: [ExplorerPrimaryKeyValue(column: "id", value: "7")],
            newValue: "new@example.test"
        ))
        guard case let .loaded(updatedSnapshot) = viewModel.tableState else {
            return XCTFail("Saving a cell should keep the current table page visible")
        }
        XCTAssertEqual(updatedSnapshot.cells[0][1].displayText, "new@example.test")
        XCTAssertEqual(viewModel.cellEditState, .succeeded("Updated email."))
    }

    func testDeleteRowsUsesPrimaryKeyAndRemovesRowsFromCurrentPage() async {
        let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
        let table = ExplorerTable(database: database, name: "users")
        let snapshot = ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "email", type: "VARCHAR(255)", isNullable: false)
            ],
            rows: [["7", "seven@example.test"], ["9", "nine@example.test"]],
            offset: 0,
            hasMore: false
        )
        let recorder = RowDeleteRecorder()
        let client = GeneratedExplorerClient(operations: .init(
            profiles: { [] },
            save: { _ in throw ExplorerClientError.bindingsUnavailable },
            delete: { _ in },
            test: { _ in },
            searchDatabases: { _, _, _ in .init(items: [], hasMore: false) },
            resolveDatabase: { _, _ in nil },
            tables: { _, _ in .init(items: [], hasMore: false) },
            browse: { _, _, _ in snapshot },
            browseInSession: { _, _, _, _ in snapshot },
            deleteRows: { _, sessionID, command in
                recorder.record(sessionID: sessionID, command: command)
                return 1
            }
        ))
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: table)
        await settle()

        let didDelete = await viewModel.deleteRows(IndexSet(integer: 0))
        XCTAssertTrue(didDelete)
        XCTAssertEqual(recorder.sessionID, viewModel.activeContextID.uuidString)
        XCTAssertEqual(recorder.command, ExplorerRowDelete(
            rows: [[ExplorerPrimaryKeyValue(column: "id", value: "7")]]
        ))
        guard case let .loaded(updatedSnapshot) = viewModel.tableState else {
            return XCTFail("Deleting rows should keep the current table page visible")
        }
        XCTAssertEqual(updatedSnapshot.cells.count, 1)
        XCTAssertEqual(updatedSnapshot.cells[0][0].displayText, "9")
        XCTAssertEqual(viewModel.cellEditState, .succeeded("Deleted 1 row."))
    }

    private func makeWriteConfirmationViewModel(
        cellRecorder: CellUpdateRecorder,
        deleteRecorder: RowDeleteRecorder
    ) async -> ExplorerViewModel {
        let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
        let table = ExplorerTable(database: database, name: "users")
        let snapshot = ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "email", type: "VARCHAR(255)", isNullable: false)
            ],
            rows: [["7", "old@example.test"]],
            offset: 0,
            hasMore: false
        )
        var operations = GeneratedExplorerClient.Operations(
            profiles: { [] },
            save: { _ in throw ExplorerClientError.bindingsUnavailable },
            delete: { _ in },
            test: { _ in },
            searchDatabases: { _, _, _ in .init(items: [], hasMore: false) },
            resolveDatabase: { _, _ in nil },
            tables: { _, _ in .init(items: [], hasMore: false) },
            browse: { _, _, _ in snapshot },
            browseInSession: { _, _, _, _ in snapshot },
            updateCell: { _, sessionID, command in cellRecorder.record(sessionID: sessionID, command: command) },
            deleteRows: { _, sessionID, command in
                deleteRecorder.record(sessionID: sessionID, command: command)
                return 1
            }
        )
        operations.previewCellUpdate = { _, _, command in
            "UPDATE `tenant_a`.`users` SET `\(command.targetColumn)` = '...' WHERE `id` = '7'"
        }
        operations.previewRowDelete = { _, _, command in
            command.rows.map { _ in "DELETE FROM `tenant_a`.`users` WHERE `id` = '7'" }
        }
        let viewModel = ExplorerViewModel(client: GeneratedExplorerClient(operations: operations))
        viewModel.select(table: table)
        await settle()
        return viewModel
    }

    func testCellUpdateConfirmationShowsSQLAndWritesOnlyOnConfirm() async {
        let cellRecorder = CellUpdateRecorder()
        let viewModel = await makeWriteConfirmationViewModel(cellRecorder: cellRecorder, deleteRecorder: RowDeleteRecorder())

        await viewModel.requestCellUpdateConfirmation(row: 0, column: 1, newValue: "new@example.test")
        XCTAssertEqual(
            viewModel.pendingWriteConfirmation?.statements,
            ["UPDATE `tenant_a`.`users` SET `email` = '...' WHERE `id` = '7'"]
        )
        XCTAssertNil(cellRecorder.command, "Preview must not write")

        let didWrite = await viewModel.confirmPendingWrite()
        XCTAssertTrue(didWrite)
        XCTAssertNil(viewModel.pendingWriteConfirmation)
        XCTAssertEqual(cellRecorder.command?.newValue, "new@example.test")
    }

    func testWriteConfirmationCancelWritesNothing() async {
        let cellRecorder = CellUpdateRecorder()
        let deleteRecorder = RowDeleteRecorder()
        let viewModel = await makeWriteConfirmationViewModel(cellRecorder: cellRecorder, deleteRecorder: deleteRecorder)

        await viewModel.requestRowDeleteConfirmation(IndexSet(integer: 0))
        XCTAssertEqual(viewModel.pendingWriteConfirmation?.statements.count, 1)
        viewModel.cancelPendingWrite()
        XCTAssertNil(viewModel.pendingWriteConfirmation)
        let didWrite = await viewModel.confirmPendingWrite()
        XCTAssertFalse(didWrite)
        XCTAssertNil(deleteRecorder.command)
        XCTAssertNil(cellRecorder.command)
    }

    func testRowDeleteConfirmationDeletesOnConfirm() async {
        let deleteRecorder = RowDeleteRecorder()
        let viewModel = await makeWriteConfirmationViewModel(cellRecorder: CellUpdateRecorder(), deleteRecorder: deleteRecorder)

        await viewModel.requestRowDeleteConfirmation(IndexSet(integer: 0))
        let didWrite = await viewModel.confirmPendingWrite()
        XCTAssertTrue(didWrite)
        XCTAssertEqual(deleteRecorder.command, ExplorerRowDelete(rows: [[ExplorerPrimaryKeyValue(column: "id", value: "7")]]))
    }

    /// Confirming a delete first copies the affected rows' full INSERT SQL so
    /// the delete stays reversible by hand. Nothing is copied while the
    /// confirmation is only previewed: cancelling must not replace the
    /// clipboard.
    func testRowDeleteConfirmationCopiesInsertBackupOnConfirm() async {
        let deleteRecorder = RowDeleteRecorder()
        let viewModel = await makeWriteConfirmationViewModel(cellRecorder: CellUpdateRecorder(), deleteRecorder: deleteRecorder)

        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString("sentinel", forType: .string)

        await viewModel.requestRowDeleteConfirmation(IndexSet(integer: 0))
        XCTAssertEqual(
            NSPasteboard.general.string(forType: .string),
            "sentinel",
            "Previewing a delete must not replace the clipboard."
        )

        let didWrite = await viewModel.confirmPendingWrite()
        XCTAssertTrue(didWrite)
        XCTAssertEqual(
            NSPasteboard.general.string(forType: .string),
            "INSERT INTO `users` (`id`, `email`) VALUES\n(7, 'old@example.test');\n"
        )
        XCTAssertEqual(
            deleteRecorder.command,
            ExplorerRowDelete(rows: [[ExplorerPrimaryKeyValue(column: "id", value: "7")]]),
            "The copied backup rows are the rows the delete targets."
        )
    }

    func testRowDeleteCancelLeavesTheClipboardUntouched() async {
        let deleteRecorder = RowDeleteRecorder()
        let viewModel = await makeWriteConfirmationViewModel(cellRecorder: CellUpdateRecorder(), deleteRecorder: deleteRecorder)

        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString("sentinel", forType: .string)

        await viewModel.requestRowDeleteConfirmation(IndexSet(integer: 0))
        viewModel.cancelPendingWrite()
        XCTAssertNil(viewModel.pendingWriteConfirmation)
        XCTAssertNil(deleteRecorder.command)
        XCTAssertEqual(NSPasteboard.general.string(forType: .string), "sentinel")
    }

    func testFullCellReadUsesPrimaryKeyAndReturnsCompleteValue() async throws {
        let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
        let table = ExplorerTable(database: database, name: "users")
        let snapshot = ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "payload", type: "JSON", isNullable: true)
            ],
            rows: [["7", String(repeating: "preview", count: 200)]],
            offset: 0,
            hasMore: false
        )
        let recorder = CellReadRecorder()
        let client = GeneratedExplorerClient(operations: .init(
            profiles: { [] },
            save: { _ in throw ExplorerClientError.bindingsUnavailable },
            delete: { _ in },
            test: { _ in },
            searchDatabases: { _, _, _ in .init(items: [], hasMore: false) },
            resolveDatabase: { _, _ in nil },
            tables: { _, _ in .init(items: [], hasMore: false) },
            browse: { _, _, _ in snapshot },
            browseInSession: { _, _, _, _ in snapshot },
            readCell: { _, sessionID, targetColumn, primaryKeyValues in
                recorder.record(
                    sessionID: sessionID,
                    targetColumn: targetColumn,
                    primaryKeyValues: primaryKeyValues
                )
                return "{\"full\":true}"
            }
        ))
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: table)
        await settle()

        let value = try await viewModel.readFullCellValue(row: 0, column: 1)

        XCTAssertEqual(value, "{\"full\":true}")
        XCTAssertEqual(recorder.sessionID, viewModel.activeContextID.uuidString)
        XCTAssertEqual(recorder.targetColumn, "payload")
        XCTAssertEqual(recorder.primaryKeyValues, [ExplorerPrimaryKeyValue(column: "id", value: "7")])
    }

    func testReadWriteDraftCanBeTestedExplicitly() async {
        let viewModel = ExplorerViewModel(client: makeClient())
        viewModel.profileDraft = ExplorerProfileDraft(
            name: "SDM tunnel", host: "127.0.0.1", port: "3306",
            accessMode: .readWrite
        )

        await viewModel.testProfile()

        XCTAssertEqual(viewModel.profileActionState, .succeeded("Connection succeeded."))
    }

    func testSortAndFilterMapToNextBrowseRequestAndResetOffset() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()
        viewModel.nextPage()
        await settle()
        XCTAssertEqual(viewModel.loadedSnapshot?.offset, 25)

        viewModel.setSortColumn("id")
        viewModel.setSortDirection(.descending)
        await settle()
        XCTAssertEqual(viewModel.loadedSnapshot?.offset, 0)

        viewModel.setFilterColumn("id")
        viewModel.setFilterOperator(.equal)
        viewModel.setFilterValue("42")
        viewModel.applyFilter()
        await settle()

        XCTAssertEqual(client.browseRecorder.last, ExplorerTableBrowseRequest(
            offset: 0,
            pageSize: .twentyFive,
            sort: .init(column: "id", direction: .descending),
            filter: .init(column: "id", operator: .equal, value: "42")
        ))
    }

    func testPersistentFilterRowsDefaultToPrimaryKeyAndApplyWithAnd() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()

        XCTAssertEqual(viewModel.filterRows.count, 1)
        XCTAssertEqual(viewModel.filterRows[0].column, "id")
        XCTAssertFalse(viewModel.filterRows[0].isEnabled)

        let first = viewModel.filterRows[0]
        viewModel.setFilterRowEnabled(first.id, enabled: true)
        viewModel.setFilterRowOperator(first.id, operator: .equal)
        viewModel.setFilterRowValue(first.id, value: "42")
        viewModel.addFilterRow()
        let second = try! XCTUnwrap(viewModel.filterRows.last)
        viewModel.setFilterRowEnabled(second.id, enabled: true)
        viewModel.setFilterRowColumn(second.id, column: "id")
        viewModel.setFilterRowOperator(second.id, operator: .greaterThan)
        viewModel.setFilterRowValue(second.id, value: "10")
        viewModel.applyFilters()
        await settle()

        XCTAssertEqual(client.browseRecorder.last?.filters, [
            .init(column: "id", operator: .equal, value: "42"),
            .init(column: "id", operator: .greaterThan, value: "10")
        ])

        viewModel.setFilterRowEnabled(first.id, enabled: false)
        viewModel.applyFilters()
        await settle()

        XCTAssertEqual(viewModel.filterRows.count, 2)
        XCTAssertFalse(viewModel.filterRows.first(where: { $0.id == first.id })?.isEnabled == true)
        XCTAssertEqual(client.browseRecorder.last?.filters, [
            .init(column: "id", operator: .greaterThan, value: "10")
        ])
    }

    func testTypingChecksTheRowAndClearingTheValueUnchecksIt() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()

        let row = try! XCTUnwrap(viewModel.filterRows.first)
        XCTAssertFalse(row.isEnabled)

        viewModel.setFilterRowValue(row.id, value: "42")
        XCTAssertTrue(viewModel.filterRows[0].isEnabled)

        viewModel.setFilterRowValue(row.id, value: "")
        XCTAssertFalse(viewModel.filterRows[0].isEnabled)
    }

    func testSetAllFilterRowsEnabledTogglesEveryRowWithAColumn() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()
        viewModel.addFilterRow()

        viewModel.setAllFilterRowsEnabled(true)
        XCTAssertTrue(viewModel.filterRows.allSatisfy(\.isEnabled))

        viewModel.setAllFilterRowsEnabled(false)
        XCTAssertTrue(viewModel.filterRows.allSatisfy { !$0.isEnabled })
    }

    func testFilterEditsSelectAndEnableTheTouchedRow() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        viewModel.addFilterRow()
        let row = try! XCTUnwrap(viewModel.filterRows.last)
        XCTAssertEqual(viewModel.selectedFilterRowID, row.id)

        viewModel.setFilterRowValue(row.id, value: "42")

        XCTAssertEqual(viewModel.selectedFilterRowID, row.id)
        XCTAssertTrue(viewModel.filterRows.last?.isEnabled == true)
    }

    func testChangingColumnReplacesAnIncompatibleOperator() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        let row = try! XCTUnwrap(viewModel.filterRows.first)
        viewModel.setFilterRowColumn(row.id, column: "email")
        viewModel.setFilterRowOperator(row.id, operator: .matchesRegex)
        viewModel.setFilterRowValue(row.id, value: "@example\\.com$")
        viewModel.setFilterRowColumn(row.id, column: "id")

        XCTAssertEqual(viewModel.filterRows.first?.operator, .equal)
        XCTAssertEqual(viewModel.filterRows.first?.value, "")
    }

    func testBetweenRequiresAndSendsBothValues() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        let row = try! XCTUnwrap(viewModel.filterRows.first)
        viewModel.setFilterRowEnabled(row.id, enabled: true)
        viewModel.setFilterRowOperator(row.id, operator: .between)
        viewModel.setFilterRowValue(row.id, value: "10")
        viewModel.applyFilters()
        XCTAssertEqual(viewModel.filterValidationMessage, "Enter both range values.")

        viewModel.setFilterRowSecondValue(row.id, value: "20")
        viewModel.applyFilters()
        await settle()
        XCTAssertEqual(
            client.browseRecorder.last?.filters,
            [.init(column: "id", operator: .between, value: "10", secondValue: "20")]
        )
    }

    func testInListSendsRawListValueWithParenthesesOrWithout() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        let row = try! XCTUnwrap(viewModel.filterRows.first)
        viewModel.setFilterRowEnabled(row.id, enabled: true)
        viewModel.setFilterRowOperator(row.id, operator: .inList)
        viewModel.setFilterRowValue(row.id, value: "(1, 2, 3)")
        viewModel.applyFilters()
        await settle()
        // Swift passes the raw list through untouched; the Rust connector
        // owns paren-tolerant splitting, so both spellings stay valid here.
        XCTAssertEqual(
            client.browseRecorder.last?.filters,
            [.init(column: "id", operator: .inList, value: "(1, 2, 3)")]
        )

        viewModel.setFilterRowValue(row.id, value: "1, 2, 3")
        viewModel.applyFilters()
        await settle()
        XCTAssertEqual(
            client.browseRecorder.last?.filters,
            [.init(column: "id", operator: .inList, value: "1, 2, 3")]
        )
    }

    func testNotBetweenSendsBothValuesAndSwitchingOperatorClearsSecondValue() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        let row = try! XCTUnwrap(viewModel.filterRows.first)
        viewModel.setFilterRowEnabled(row.id, enabled: true)
        viewModel.setFilterRowOperator(row.id, operator: .notBetween)
        viewModel.setFilterRowValue(row.id, value: "10")
        viewModel.setFilterRowSecondValue(row.id, value: "20")
        viewModel.applyFilters()
        await settle()
        XCTAssertEqual(
            client.browseRecorder.last?.filters,
            [.init(column: "id", operator: .notBetween, value: "10", secondValue: "20")]
        )

        viewModel.setFilterRowOperator(row.id, operator: .equal)
        XCTAssertEqual(viewModel.filterRows.first?.secondValue, "")
    }

    func testIncompatibleOperatorIsRejectedWithActionableMessage() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        let row = try! XCTUnwrap(viewModel.filterRows.first)
        viewModel.setFilterRowEnabled(row.id, enabled: true)
        viewModel.setFilterRowOperator(row.id, operator: .matchesRegex)
        viewModel.setFilterRowValue(row.id, value: "row-.*")
        viewModel.applyFilters()
        XCTAssertEqual(viewModel.filterValidationMessage, "Choose an operator supported by this column.")
    }

    func testRefreshAppliesLatestDraftFilterAndSortState() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        let row = try! XCTUnwrap(viewModel.filterRows.first)
        viewModel.setFilterRowValue(row.id, value: "42")
        viewModel.setSortColumn("id")
        viewModel.setSortDirection(.descending)
        await settle()

        // The value edit is still draft state; Cmd-R/refresh must promote it
        // into the exact request sent to the database.
        viewModel.refreshTable()
        await settle()

        XCTAssertEqual(client.browseRefreshRecorder.all.last, true)
        XCTAssertEqual(client.browseRecorder.last, ExplorerTableBrowseRequest(
            offset: 0,
            pageSize: .twentyFive,
            sort: .init(column: "id", direction: .descending),
            filter: .init(column: "id", operator: .equal, value: "42")
        ))
    }

    func testApplyingIdenticalFiltersTwiceAlwaysFetchesFreshPages() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        let initialBrowseCount = client.browseRecorder.all.count
        viewModel.applyFilters()
        await settle()
        viewModel.applyFilters()
        await settle()

        XCTAssertEqual(client.browseRecorder.all.count, initialBrowseCount + 2)
        XCTAssertEqual(Array(client.browseRefreshRecorder.all.suffix(2)), [true, true])
    }

    func testChangingFiltersAndApplyingAlwaysFetchesFreshPage() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        viewModel.setFilterColumn("id")
        viewModel.setFilterOperator(.equal)
        viewModel.setFilterValue("42")
        let beforeFirstApply = client.browseRecorder.all.count
        viewModel.applyFilters()
        await settle()
        XCTAssertEqual(client.browseRecorder.all.count, beforeFirstApply + 1)
        XCTAssertEqual(client.browseRefreshRecorder.all.last, true)

        viewModel.setFilterValue("43")
        let beforeSecondApply = client.browseRecorder.all.count
        viewModel.applyFilters()
        await settle()
        XCTAssertEqual(client.browseRecorder.all.count, beforeSecondApply + 1)
        XCTAssertEqual(client.browseRefreshRecorder.all.last, true)
    }

    func testCellFilterApplyAlwaysFetchesFreshPage() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        let beforeApply = client.browseRecorder.all.count
        viewModel.addCellFilter(CellFilterRowAction(column: "id", operator: .equal, value: "42"))
        await settle()

        XCTAssertEqual(client.browseRecorder.all.count, beforeApply + 1)
        XCTAssertEqual(client.browseRefreshRecorder.all.last, true)
        XCTAssertEqual(viewModel.activeBrowseRequest.filters, [
            .init(column: "id", operator: .equal, value: "42")
        ])
    }

    func testClearingPersistentFilterRowsReloadsWithoutFilters() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        let row = try! XCTUnwrap(viewModel.filterRows.first)
        viewModel.setFilterRowEnabled(row.id, enabled: true)
        viewModel.setFilterRowValue(row.id, value: "42")
        viewModel.applyFilters()
        await settle()
        let beforeClear = client.browseRecorder.all.count
        viewModel.clearFilter()
        await settle()

        XCTAssertEqual(client.browseRecorder.all.count, beforeClear + 1)
        XCTAssertEqual(client.browseRefreshRecorder.all.last, true)
        XCTAssertEqual(client.browseRecorder.last?.filters, [])
        XCTAssertEqual(viewModel.filterRows.count, 1)
        XCTAssertFalse(viewModel.filterRows[0].isEnabled)
    }

    func testHeaderSortMenuAppliesDatabaseSortThenClears() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()

        viewModel.applyDatabaseSort(column: "id", direction: .ascending)
        await settle()
        XCTAssertEqual(client.browseRecorder.last?.sort, .init(column: "id", direction: .ascending))
        XCTAssertEqual(viewModel.sortScope, .database)

        viewModel.applyDatabaseSort(column: "id", direction: .descending)
        await settle()
        XCTAssertEqual(client.browseRecorder.last?.sort, .init(column: "id", direction: .descending))

        viewModel.clearSort()
        await settle()
        XCTAssertNil(client.browseRecorder.last?.sort)
        XCTAssertEqual(viewModel.sortColumn, "")
        XCTAssertEqual(viewModel.sortDirection, .ascending)
        XCTAssertEqual(viewModel.sortScope, .database)
    }

    func testLocalSortReordersPageWithoutIssuingRequests() async {
        let client = makeClient(browseRows: [["3"], ["1"], ["2"]])
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        let baseline = client.browseRecorder.all.count

        XCTAssertTrue(viewModel.applyLocalSort(column: "id", direction: .ascending))
        XCTAssertEqual(viewModel.sortScope, .currentPage)
        XCTAssertEqual(viewModel.loadedSnapshot?.cells.map { $0.map(\.displayText) }, [["1"], ["2"], ["3"]])
        XCTAssertEqual(client.browseRecorder.all.count, baseline)
        XCTAssertNil(client.browseRecorder.last?.sort)

        XCTAssertTrue(viewModel.applyLocalSort(column: "id", direction: .descending))
        XCTAssertEqual(viewModel.loadedSnapshot?.cells.map { $0.map(\.displayText) }, [["3"], ["2"], ["1"]])
        XCTAssertEqual(client.browseRecorder.all.count, baseline)
    }

    func testLocalSortRefusedWhenPageHoldsTruncatedPreviews() async {
        let client = makeClient(browseRows: [["3"], ["1"]], truncatedColumn: 0)
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        let baseline = client.browseRecorder.all.count

        XCTAssertFalse(viewModel.applyLocalSort(column: "id", direction: .ascending))
        XCTAssertEqual(viewModel.sortColumn, "")
        XCTAssertEqual(viewModel.sortScope, .database)
        XCTAssertEqual(client.browseRecorder.all.count, baseline)
    }

    func testClearLocalSortRestoresOriginalOrderWithoutRefetch() async {
        let client = makeClient(browseRows: [["3"], ["1"], ["2"]])
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        viewModel.applyLocalSort(column: "id", direction: .ascending)
        let baseline = client.browseRecorder.all.count

        viewModel.clearSort()
        XCTAssertEqual(viewModel.loadedSnapshot?.cells.map { $0.map(\.displayText) }, [["3"], ["1"], ["2"]])
        XCTAssertEqual(viewModel.sortColumn, "")
        XCTAssertEqual(viewModel.sortScope, .database)
        XCTAssertEqual(client.browseRecorder.all.count, baseline)
    }

    func testRefreshDiscardsLocalSort() async {
        let client = makeClient(browseRows: [["3"], ["1"], ["2"]])
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        viewModel.applyLocalSort(column: "id", direction: .ascending)

        viewModel.refreshTable()
        await settle()

        XCTAssertEqual(viewModel.sortColumn, "")
        XCTAssertEqual(viewModel.sortScope, .database)
        XCTAssertNil(client.browseRecorder.last?.sort)
        XCTAssertEqual(client.browseRefreshRecorder.all.last, true)
    }

    func testApplyFiltersDiscardsLocalSortWhileKeepingFilters() async {
        let client = makeClient(browseRows: [["3"], ["1"], ["2"]])
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        viewModel.applyLocalSort(column: "id", direction: .ascending)

        viewModel.setFilterColumn("id")
        viewModel.setFilterOperator(.equal)
        viewModel.setFilterValue("1")
        viewModel.applyFilters()
        await settle()

        XCTAssertEqual(viewModel.sortColumn, "")
        XCTAssertEqual(viewModel.sortScope, .database)
        XCTAssertEqual(client.browseRecorder.last?.filters, [
            ExplorerTableFilter(column: "id", operator: .equal, value: "1")
        ])
        XCTAssertNil(client.browseRecorder.last?.sort)
    }

    func testDatabaseSortSurvivesRefresh() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        viewModel.applyDatabaseSort(column: "id", direction: .descending)
        await settle()

        viewModel.refreshTable()
        await settle()

        XCTAssertEqual(viewModel.sortColumn, "id")
        XCTAssertEqual(viewModel.sortScope, .database)
        XCTAssertEqual(client.browseRecorder.last?.sort, .init(column: "id", direction: .descending))
    }

    func testChangingPageSizeReloadsFirstPageWithChosenBound() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()
        viewModel.nextPage()
        await settle()
        viewModel.setBrowsePageSize(.fifty)
        await settle()

        XCTAssertEqual(viewModel.loadedSnapshot?.offset, 0)
        XCTAssertEqual(client.browseRecorder.last?.pageSize, .fifty)
    }

    func testRetryRepeatsTheExactFailedBrowseRequest() async {
        let client = FailingFirstBrowseClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()
        viewModel.setBrowsePageSize(.fifty)
        await settle()
        viewModel.setSortColumn("id")
        await settle()
        viewModel.setSortDirection(.descending)
        await settle()
        viewModel.setFilterColumn("id")
        viewModel.setFilterOperator(.equal)
        viewModel.setFilterValue("42")
        viewModel.applyFilter()
        await settle()

        XCTAssertEqual(viewModel.tableState, .failed("Temporary tunnel failure"))
        let failedRequest = client.browseRecorder.last
        XCTAssertEqual(failedRequest, ExplorerTableBrowseRequest(
            offset: 0,
            pageSize: .fifty,
            sort: .init(column: "id", direction: .descending),
            filter: .init(column: "id", operator: .equal, value: "42")
        ))

        viewModel.retryCurrentLoad()
        await settle()

        XCTAssertEqual(Array(client.browseRecorder.all.suffix(2)), [failedRequest, failedRequest].compactMap { $0 })
        XCTAssertEqual(viewModel.loadedSnapshot?.offset, 0)
    }

    func testRetryAfterNextPageFailureForcesRefreshFetch() async {
        let client = SucceedThenFailNextPageClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(table: client.table)
        await settle()
        XCTAssertEqual(viewModel.loadedSnapshot?.offset, 0)
        XCTAssertNil(viewModel.retainedDataError)

        viewModel.nextPage()
        await settle()

        XCTAssertEqual(
            viewModel.loadedSnapshot?.offset, 0,
            "the failed page turn must keep the displayed page installed"
        )
        XCTAssertNotNil(
            viewModel.retainedDataError,
            "the failed re-read must surface as a banner over retained data"
        )

        viewModel.retryCurrentLoad()
        await settle()

        XCTAssertEqual(
            client.refreshFlags, [false, false, true],
            "retry must always fetch instead of reusing the failed attempt's refresh flag"
        )
        XCTAssertNil(viewModel.retainedDataError)
        XCTAssertEqual(viewModel.loadedSnapshot?.offset, 25)
    }

    func testTableSearchFiltersLoadedCatalogInMemory() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(database: client.database)
        await settle()
        viewModel.tableSearchText = "user"

        XCTAssertEqual(
            viewModel.filteredTables.map(\.name),
            ["users", "tenant_users"],
            "'users' starts with the query so it outranks 'tenant_users'"
        )
        XCTAssertEqual(viewModel.tablesState, .loaded(client.availableTables))
    }

    func testTableSearchSupportsTokenQueriesAndPrefixRanking() async {
        let profile = ExplorerProfile(
            id: "profile-search", name: "Staging", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required
        )
        let database = ExplorerDatabase(profileID: profile.id, name: "tenant_a")
        let client = FakeExplorerClient(
            savedProfile: profile,
            database: database,
            table: ExplorerTable(database: database, name: "background_workflow"),
            availableTables: [
                ExplorerTable(database: database, name: "workflow_runs"),
                ExplorerTable(database: database, name: "background_workflow"),
                ExplorerTable(database: database, name: "background_runs")
            ],
            browseRecorder: BrowseRequestRecorder(),
            sessionCache: nil
        )
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(database: database)
        await settle()
        viewModel.tableSearchText = "auto work"
        XCTAssertEqual(viewModel.filteredTables.map(\.name), ["background_workflow"])

        viewModel.tableSearchText = "auto"
        XCTAssertEqual(
            viewModel.filteredTables.map(\.name),
            ["background_workflow", "background_runs"],
            "starting matches rank first"
        )
    }

    func testChangingDatabaseClearsTableFilterBeforeLoadingItsCatalog() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.tableSearchText = "stale"

        viewModel.select(database: client.database)

        XCTAssertEqual(viewModel.tableSearchText, "")
    }

    func testExplicitTableCatalogRefreshReloadsActiveDatabaseOnce() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(database: client.database)
        await settle()
        XCTAssertEqual(client.tableLoadRecorder.all, [false])

        viewModel.loadTables(in: client.database, refresh: true)
        await settle()

        XCTAssertEqual(client.tableLoadRecorder.all, [false, true])
        XCTAssertEqual(viewModel.selectedDatabase, client.database)
    }

    func testNewContextIsBlankAndRequiresConnectionThenDatabase() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        await settle()
        viewModel.select(table: client.table)
        await settle()

        let firstContextID = viewModel.activeContextID
        viewModel.addContext()
        XCTAssertEqual(viewModel.contexts.count, 2)
        XCTAssertNotEqual(viewModel.activeContextID, firstContextID)
        XCTAssertNil(viewModel.selectedProfileID)
        XCTAssertNil(viewModel.selectedDatabase)
        XCTAssertNil(viewModel.selectedTable)
        XCTAssertEqual(viewModel.tableState, .idle)
        XCTAssertEqual(viewModel.browsePageSize, .twentyFive)

        viewModel.select(profile: client.savedProfile)
        await settle()
        XCTAssertEqual(viewModel.selectedProfileID, client.savedProfile.id)
        XCTAssertNil(viewModel.selectedDatabase, "Choosing a connection must not choose its default database")

        viewModel.select(database: client.database)
        await settle()
        XCTAssertEqual(viewModel.selectedDatabase, client.database)
        XCTAssertEqual(viewModel.tablesState, .loaded(client.availableTables))
    }

    func testSwitchingContextsPreservesCatalogNavigationWithoutRefetch() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        await settle()
        viewModel.tableSearchText = "user"
        let firstContextID = viewModel.activeContextID
        let browseCountBeforeSwitch = client.browseRecorder.all.count

        viewModel.addContext()
        let secondContextID = viewModel.activeContextID
        viewModel.select(profile: client.savedProfile)
        let secondDatabase = ExplorerDatabase(profileID: client.savedProfile.id, name: "tenant_b")
        viewModel.select(database: secondDatabase)
        await settle()
        viewModel.tableSearchText = "audit"
        viewModel.activateContext(firstContextID)

        XCTAssertEqual(viewModel.tableSearchText, "user")
        XCTAssertEqual(viewModel.selectedDatabase, client.database)
        XCTAssertEqual(
            viewModel.filteredTables.map(\.name),
            ["users", "tenant_users"],
            "'users' starts with the query so it outranks 'tenant_users'"
        )
        XCTAssertEqual(client.browseRecorder.all.count, browseCountBeforeSwitch)

        viewModel.activateContext(secondContextID)
        XCTAssertEqual(viewModel.tableSearchText, "audit")
        XCTAssertEqual(viewModel.selectedDatabase, secondDatabase)
    }

    func testChoosingAlreadyOpenDatabaseLoadsItInTheCurrentTab() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        await settle()
        let originalContextID = viewModel.activeContextID

        // A second view of the same cluster/database is a normal debugging
        // need, so choosing it from a new tab loads it there instead of
        // stealing focus back to the existing tab.
        viewModel.addContext()
        XCTAssertEqual(viewModel.contexts.count, 2)
        let secondContextID = viewModel.activeContextID
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)

        XCTAssertEqual(viewModel.contexts.count, 2)
        XCTAssertEqual(viewModel.activeContextID, secondContextID)
        XCTAssertNotEqual(viewModel.activeContextID, originalContextID)
        XCTAssertEqual(viewModel.selectedDatabase, client.database)
    }

    func testTabTitleShowsTableOnceSelected() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.savedProfile)
        XCTAssertEqual(
            viewModel.contexts[0].title(profiles: viewModel.profiles),
            "\(client.savedProfile.name) · Choose database"
        )
        viewModel.select(database: client.database)
        XCTAssertEqual(
            viewModel.contexts[0].title(profiles: viewModel.profiles),
            "\(client.savedProfile.name) · \(client.database.name)"
        )
        viewModel.select(table: client.table)
        await settle()
        XCTAssertEqual(
            viewModel.contexts[0].title(profiles: viewModel.profiles),
            "\(client.savedProfile.name) · \(client.database.name) › \(client.table.name)"
        )
    }

    func testRequestGridFindBumpsTheFindGeneration() {
        let viewModel = ExplorerViewModel(client: makeClient())
        XCTAssertEqual(viewModel.gridFindRequestGeneration, 0)
        viewModel.requestGridFind()
        viewModel.requestGridFind()
        XCTAssertEqual(viewModel.gridFindRequestGeneration, 2)
    }

    func testClosingLastContextLeavesOneUsableContext() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        let onlyID = viewModel.activeContextID

        viewModel.closeContext(onlyID)
        await settle()

        XCTAssertEqual(viewModel.contexts.count, 1)
        XCTAssertNotEqual(viewModel.activeContextID, onlyID)
        XCTAssertNil(viewModel.selectedProfileID)
    }

    func testCloseActiveTabAlwaysClosesAndKeepsOneBlankTab() {
        let viewModel = ExplorerViewModel(client: makeClient())
        let onlyID = viewModel.activeContextID

        viewModel.closeActiveTab()
        XCTAssertEqual(viewModel.contexts.count, 1)
        XCTAssertNotEqual(viewModel.activeContextID, onlyID)
        XCTAssertNil(viewModel.selectedProfileID)

        let replacementID = viewModel.activeContextID
        viewModel.addContext()
        let secondID = viewModel.activeContextID
        viewModel.closeActiveTab()

        XCTAssertEqual(viewModel.contexts.count, 1)
        XCTAssertEqual(viewModel.activeContextID, replacementID)
        XCTAssertNotEqual(viewModel.activeContextID, secondID)
    }

    func testContextCountIsBoundedAtEight() {
        let viewModel = ExplorerViewModel(client: makeClient())

        for _ in 0..<12 { viewModel.addContext() }

        XCTAssertEqual(viewModel.contexts.count, 8)
        XCTAssertFalse(viewModel.canAddContext)
    }

    func testDuplicateContextCopiesNavigationTableAndBrowseControls() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        await settle()
        viewModel.select(table: client.table)
        await settle()
        viewModel.setBrowsePageSize(.fifty)
        viewModel.setSortColumn("id")
        viewModel.setSortDirection(.descending)
        await settle()
        let originalID = viewModel.activeContextID

        viewModel.duplicateActiveContext()
        await settle()

        XCTAssertEqual(viewModel.contexts.count, 2)
        XCTAssertNotEqual(viewModel.activeContextID, originalID)
        XCTAssertEqual(viewModel.selectedProfileID, client.savedProfile.id)
        XCTAssertEqual(viewModel.selectedDatabase, client.database)
        XCTAssertEqual(viewModel.selectedTable, client.table)
        // F-075 true copy: the duplicate carries the source tab's exact
        // applied page size and database sort in its own session namespace.
        XCTAssertEqual(viewModel.browsePageSize, .fifty)
        XCTAssertEqual(viewModel.sortColumn, "id")
        XCTAssertEqual(viewModel.sortDirection, .descending)
        XCTAssertEqual(viewModel.loadedSnapshot?.offset, 0)

        let duplicateID = viewModel.activeContextID
        viewModel.activateContext(originalID)
        await settle()
        XCTAssertEqual(viewModel.selectedProfileID, client.savedProfile.id)
        XCTAssertEqual(viewModel.selectedDatabase, client.database)
        XCTAssertEqual(viewModel.selectedTable, client.table)

        viewModel.activateContext(duplicateID)
        await settle()
        XCTAssertEqual(viewModel.selectedTable, client.table)
    }

    func testDuplicateRequiresDatabaseAndCapacity() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()

        XCTAssertFalse(viewModel.canDuplicateContext)
        viewModel.duplicateActiveContext()
        XCTAssertEqual(viewModel.contexts.count, 1)

        viewModel.select(profile: client.savedProfile)
        XCTAssertFalse(viewModel.canDuplicateContext)
        viewModel.select(database: client.database)
        await settle()
        XCTAssertTrue(viewModel.canDuplicateContext)

        for _ in 0..<7 { viewModel.addContext() }
        XCTAssertEqual(viewModel.contexts.count, 8)
        XCTAssertFalse(viewModel.canDuplicateContext)
    }

    func testOpenTableInNewTabScopesToItsProfileAndDatabase() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        await settle()
        let originalID = viewModel.activeContextID

        viewModel.openTable(inNewTab: client.table)
        await settle()

        XCTAssertEqual(viewModel.contexts.count, 2)
        XCTAssertNotEqual(viewModel.activeContextID, originalID)
        XCTAssertEqual(viewModel.selectedProfileID, client.savedProfile.id)
        XCTAssertEqual(viewModel.selectedDatabase, client.database)
        XCTAssertEqual(viewModel.selectedTable, client.table)
        XCTAssertEqual(viewModel.loadedSnapshot?.table, client.table)

        viewModel.activateContext(originalID)
        await settle()
        XCTAssertEqual(viewModel.contexts.count, 2)
        XCTAssertEqual(viewModel.selectedDatabase, client.database)
    }

    func testOpenTableInNewTabFallsBackToInPlaceSelectionWhenTabsAreFull() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        await settle()
        for _ in 0..<7 { viewModel.addContext() }
        XCTAssertEqual(viewModel.contexts.count, 8)
        XCTAssertFalse(viewModel.canAddContext)

        viewModel.openTable(inNewTab: client.table)
        await settle()

        XCTAssertEqual(viewModel.contexts.count, 8)
        XCTAssertEqual(viewModel.selectedTable, client.table)
    }

    func testContextCyclingWrapsAndSingleContextIsNoOp() {
        let viewModel = ExplorerViewModel(client: makeClient())
        let first = viewModel.activeContextID
        viewModel.activateNextContext()
        viewModel.activatePreviousContext()
        XCTAssertEqual(viewModel.activeContextID, first)
        XCTAssertFalse(viewModel.canCycleContexts)

        viewModel.addContext()
        let second = viewModel.activeContextID
        viewModel.addContext()
        let third = viewModel.activeContextID
        XCTAssertTrue(viewModel.canCycleContexts)

        viewModel.activateNextContext()
        XCTAssertEqual(viewModel.activeContextID, first)
        viewModel.activatePreviousContext()
        XCTAssertEqual(viewModel.activeContextID, third)
        viewModel.activatePreviousContext()
        XCTAssertEqual(viewModel.activeContextID, second)
    }

    func testMovingContextPreservesActiveIdentityAndFullContextOrder() {
        let viewModel = ExplorerViewModel(client: makeClient())
        let first = viewModel.activeContextID
        let firstContext = viewModel.contexts[0]
        viewModel.addContext()
        let second = viewModel.activeContextID
        let secondContext = viewModel.contexts[1]
        viewModel.addContext()
        let third = viewModel.activeContextID
        let thirdContext = viewModel.contexts[2]

        XCTAssertTrue(viewModel.moveContext(sourceID: first, relativeTo: third))

        XCTAssertEqual(viewModel.contexts.map(\.id), [second, third, first])
        XCTAssertTrue(viewModel.contexts[0] === secondContext)
        XCTAssertTrue(viewModel.contexts[1] === thirdContext)
        XCTAssertTrue(viewModel.contexts[2] === firstContext)
        XCTAssertEqual(viewModel.activeContextID, third)
        XCTAssertFalse(viewModel.moveContext(sourceID: third, relativeTo: third))
        XCTAssertEqual(viewModel.contexts.map(\.id), [second, third, first])

        XCTAssertTrue(viewModel.moveContext(sourceID: first, relativeTo: second))
        XCTAssertEqual(viewModel.contexts.map(\.id), [first, second, third])
        XCTAssertEqual(viewModel.activeContextID, third)
    }

    func testActivatingContextByTabPositionUsesCurrentOrderAndIgnoresInvalidPositions() {
        let viewModel = ExplorerViewModel(client: makeClient())
        let first = viewModel.activeContextID
        viewModel.addContext()
        let second = viewModel.activeContextID
        viewModel.addContext()
        let third = viewModel.activeContextID

        viewModel.activateContext(at: 0)
        XCTAssertEqual(viewModel.activeContextID, first)
        viewModel.activateContext(at: 2)
        XCTAssertEqual(viewModel.activeContextID, third)
        viewModel.activateContext(at: 1)
        XCTAssertEqual(viewModel.activeContextID, second)

        viewModel.activateContext(at: -1)
        XCTAssertEqual(viewModel.activeContextID, second)
        viewModel.activateContext(at: 3)
        XCTAssertEqual(viewModel.activeContextID, second)
    }

    func testDatabaseCommitRecordsAndPromotesRecentSelection() async {
        let base = makeClient()
        let client = FakeExplorerClient(
            savedProfile: base.savedProfile,
            database: base.database,
            table: base.table,
            availableTables: base.availableTables,
            browseRecorder: BrowseRequestRecorder(),
            recentDatabaseNames: ["older", "oldest"]
        )
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.savedProfile)
        await settle()
        XCTAssertEqual(viewModel.recentDatabases.map(\.name), ["older", "oldest"])

        viewModel.select(database: client.database)
        await settle()

        XCTAssertEqual(viewModel.recentDatabases.map(\.name), [client.database.name, "older", "oldest"])
        XCTAssertEqual(client.recentDatabaseRecorder.all.map { "\($0.0):\($0.1)" }, ["profile-a:tenant_a"])
    }

    func testSavingProfileInvalidatesEveryContextUsingIt() async {
        let client = makeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        await settle()
        let firstID = viewModel.activeContextID
        viewModel.addContext()
        viewModel.select(profile: client.savedProfile)
        let secondDatabase = ExplorerDatabase(profileID: client.savedProfile.id, name: "tenant_b")
        viewModel.select(database: secondDatabase)
        await settle()
        let secondID = viewModel.activeContextID
        XCTAssertEqual(viewModel.contexts.first(where: { $0.id == firstID })?.selectedDatabase, client.database)
        XCTAssertEqual(viewModel.contexts.first(where: { $0.id == secondID })?.selectedDatabase, secondDatabase)

        viewModel.profileDraft = ExplorerProfileDraft(profile: client.savedProfile)
        await viewModel.saveProfile()

        XCTAssertNil(viewModel.contexts.first(where: { $0.id == firstID })?.selectedDatabase)
        XCTAssertNil(viewModel.contexts.first(where: { $0.id == secondID })?.selectedDatabase)
        XCTAssertTrue(viewModel.contexts.allSatisfy { $0.selectedProfileID == client.savedProfile.id })
    }

    private func settle() async {
        for _ in 0..<10 { await Task.yield() }
    }
}
