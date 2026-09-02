import Foundation
import XCTest
@testable import DBMSUI
import DBMSFFI

/// Coordinates a catalog call without sleeping. Tests can observe the exact
/// point where the sidebar request is in flight, then release it deliberately.
private actor CommandPaletteCatalogGate {
    private var isOpen = false
    private var hasEntered = false
    private var entryWaiters: [CheckedContinuation<Void, Never>] = []
    private var openWaiters: [CheckedContinuation<Void, Never>] = []

    func markEntered() {
        guard !hasEntered else { return }
        hasEntered = true
        let pending = entryWaiters
        entryWaiters.removeAll()
        pending.forEach { $0.resume() }
    }

    func waitUntilEntered() async {
        guard !hasEntered else { return }
        await withCheckedContinuation { continuation in
            entryWaiters.append(continuation)
        }
    }

    func waitUntilOpen() async {
        guard !isOpen else { return }
        await withCheckedContinuation { continuation in
            openWaiters.append(continuation)
        }
    }

    func open() {
        guard !isOpen else { return }
        isOpen = true
        let pending = openWaiters
        openWaiters.removeAll()
        pending.forEach { $0.resume() }
    }
}

/// Cache-aware test adapter for the explicit palette browse route. Its
/// counters distinguish ordinary cache reads from the only operations that
/// could contact a server: a cold catalog load and the final table browse.
final class CommandPaletteBrowseClient: ExplorerClient, @unchecked Sendable {
    let prod = ExplorerProfile(
        id: "prod", name: "Production", host: "prod.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let staging = ExplorerProfile(
        id: "staging", name: "Staging", host: "staging.example.test", port: 3306,
        username: "writer", accessMode: .readWrite, tlsMode: .required
    )

    private let lock = NSLock()
    private var warmDatabaseProfileIDs: Set<String>
    private var warmTableDatabaseIDs: Set<String>
    private let cachedTableMissDatabaseIDs: Set<String>
    private let cachedTableOverrides: [String: [ExplorerTable]]
    private let emptyTableCatalogDatabaseIDs: Set<String>
    private var databaseCatalogLoadCount = 0
    private var tableCatalogLoadCount = 0
    private var tableCatalogRequestCount = 0
    private var pageBrowseCount = 0
    private let tableCatalogGate: CommandPaletteCatalogGate?
    private let tableCatalogFailure: ExplorerClientError?

    fileprivate init(
        warmDatabases: Set<String> = [],
        warmTables: Set<String> = [],
        cachedTableMisses: Set<String> = [],
        cachedTableOverrides: [String: [ExplorerTable]] = [:],
        emptyTableCatalogs: Set<String> = [],
        tableCatalogGate: CommandPaletteCatalogGate? = nil,
        tableCatalogFailure: ExplorerClientError? = nil
    ) {
        warmDatabaseProfileIDs = warmDatabases
        warmTableDatabaseIDs = warmTables
        cachedTableMissDatabaseIDs = cachedTableMisses
        self.cachedTableOverrides = cachedTableOverrides
        emptyTableCatalogDatabaseIDs = emptyTableCatalogs
        self.tableCatalogGate = tableCatalogGate
        self.tableCatalogFailure = tableCatalogFailure
    }

    var prodDatabase: ExplorerDatabase { ExplorerDatabase(profileID: prod.id, name: "tenant_prod") }
    var archiveDatabase: ExplorerDatabase { ExplorerDatabase(profileID: prod.id, name: "archive") }
    var stagingDatabase: ExplorerDatabase { ExplorerDatabase(profileID: staging.id, name: "tenant_staging") }
    var prodTables: [ExplorerTable] {
        [ExplorerTable(database: prodDatabase, name: "events"), ExplorerTable(database: prodDatabase, name: "users")]
    }
    var stagingTables: [ExplorerTable] {
        [ExplorerTable(database: stagingDatabase, name: "audit_log")]
    }

    var databaseLoads: Int { lock.withLock { databaseCatalogLoadCount } }
    var tableLoads: Int { lock.withLock { tableCatalogLoadCount } }
    var tableRequests: Int { lock.withLock { tableCatalogRequestCount } }
    var pageBrowses: Int { lock.withLock { pageBrowseCount } }

    func profiles() async throws -> [ExplorerProfile] { [prod, staging] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { prod }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}

    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        lock.withLock {
            databaseCatalogLoadCount += 1
            warmDatabaseProfileIDs.insert(profileID)
        }
        return ExplorerCatalogResult(items: databases(for: profileID), hasMore: false)
    }

    func cachedDatabases(
        profileID: String,
        query: String
    ) -> ExplorerCatalogResult<ExplorerDatabase>? {
        guard lock.withLock({ warmDatabaseProfileIDs.contains(profileID) }) else { return nil }
        let normalized = query.lowercased()
        return ExplorerCatalogResult(
            items: databases(for: profileID).filter { normalized.isEmpty || $0.name.lowercased().contains(normalized) },
            hasMore: false
        )
    }

    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        databases(for: profileID).first { $0.name == database }
    }

    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        lock.withLock {
            tableCatalogRequestCount += 1
            if !warmTableDatabaseIDs.contains(database.id) {
                tableCatalogLoadCount += 1
                warmTableDatabaseIDs.insert(database.id)
            }
        }
        await tableCatalogGate?.markEntered()
        await tableCatalogGate?.waitUntilOpen()
        if let tableCatalogFailure { throw tableCatalogFailure }
        return ExplorerCatalogResult(items: tables(for: database), hasMore: false)
    }

    func cachedTables(in database: ExplorerDatabase) -> ExplorerCatalogResult<ExplorerTable>? {
        guard
            !cachedTableMissDatabaseIDs.contains(database.id),
            lock.withLock({ warmTableDatabaseIDs.contains(database.id) })
        else { return nil }
        return ExplorerCatalogResult(items: cachedTableOverrides[database.id] ?? tables(for: database), hasMore: false)
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        lock.withLock { pageBrowseCount += 1 }
        return ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")],
            rows: [["1"]],
            offset: request.offset,
            hasMore: false
        )
    }

    private func databases(for profileID: String) -> [ExplorerDatabase] {
        switch profileID {
        case prod.id: [prodDatabase, archiveDatabase]
        case staging.id: [stagingDatabase]
        default: []
        }
    }

    private func tables(for database: ExplorerDatabase) -> [ExplorerTable] {
        if emptyTableCatalogDatabaseIDs.contains(database.id) { return [] }
        return switch database {
        case prodDatabase: prodTables
        case archiveDatabase: [ExplorerTable(database: archiveDatabase, name: "events")]
        case stagingDatabase: stagingTables
        default: []
        }
    }
}

@MainActor
final class CommandPaletteBrowseTests: XCTestCase {
    private func makeViewModel(
        warmDatabases: Set<String> = ["prod", "staging"],
        warmTables: Set<String> = ["prod:tenant_prod", "staging:tenant_staging"],
        cachedTableMisses: Set<String> = [],
        cachedTableOverrides: [String: [ExplorerTable]] = [:],
        emptyTableCatalogs: Set<String> = [],
        tableCatalogGate: CommandPaletteCatalogGate? = nil,
        tableCatalogFailure: ExplorerClientError? = nil
    ) async -> (ExplorerViewModel, CommandPaletteBrowseClient) {
        let client = CommandPaletteBrowseClient(
            warmDatabases: warmDatabases,
            warmTables: warmTables,
            cachedTableMisses: cachedTableMisses,
            cachedTableOverrides: cachedTableOverrides,
            emptyTableCatalogs: emptyTableCatalogs,
            tableCatalogGate: tableCatalogGate,
            tableCatalogFailure: tableCatalogFailure
        )
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        return (viewModel, client)
    }

    private func item(
        _ viewModel: ExplorerViewModel,
        matching predicate: (CommandPaletteItem.Destination) -> Bool
    ) throws -> CommandPaletteItem {
        try XCTUnwrap(viewModel.commandPaletteResults.items.first(where: { predicate($0.destination) }))
    }

    private func settle() async {
        try? await Task.sleep(for: .milliseconds(50))
    }

    private func waitForTableState(
        _ viewModel: ExplorerViewModel,
        _ expected: ExplorerLoadState<[ExplorerTable]>,
        file: StaticString = #filePath,
        line: UInt = #line
    ) async {
        // Yield until the explicitly gated client call has delivered its
        // result. This has no timing assumption and keeps failures bounded.
        for _ in 0..<10_000 {
            if viewModel.tablesState == expected { return }
            await Task.yield()
        }
        XCTFail("timed out waiting for table state \(expected)", file: file, line: line)
    }

    private func enterPaletteTableLayer(
        _ viewModel: ExplorerViewModel,
        client: CommandPaletteBrowseClient
    ) throws {
        viewModel.showCommandPalette()
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == client.prod.id }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        })
    }

    func testBrowseIsAvailableWithoutAnActiveConnectionAndArrowsWouldOnlyPreview() async throws {
        let (viewModel, client) = await makeViewModel()
        XCTAssertNil(viewModel.selectedProfileID)

        viewModel.showCommandPalette()
        let browse = try item(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        }
        // This is the same selection call used by a mouse click or Return;
        // choosing the flow itself must not activate or load anything.
        viewModel.selectCommandPaletteItem(browse)

        XCTAssertEqual(viewModel.commandPaletteLayer, .connections)
        XCTAssertNil(viewModel.selectedProfileID)
        XCTAssertEqual(client.databaseLoads, 0)
        XCTAssertEqual(client.tableLoads, 0)
        XCTAssertEqual(client.pageBrowses, 0)
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["Production", "Staging"])
    }

    func testConnectionDatabaseTableStagesFilterAdvanceAndOpenExactlyOnce() async throws {
        let (viewModel, client) = await makeViewModel()
        viewModel.showCommandPalette()
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        })

        viewModel.setCommandPaletteText("prod")
        let connection = try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == "prod" }
            return false
        }
        viewModel.selectCommandPaletteItem(connection)
        XCTAssertEqual(viewModel.commandPaletteLayer, .browseDatabases(profileID: "prod"))
        XCTAssertNil(viewModel.selectedProfileID, "previewing a connection must not activate it")
        XCTAssertEqual(client.databaseLoads, 0)

        viewModel.setCommandPaletteText("tenant")
        let database = try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        }
        viewModel.acceptCommandPaletteItemWithoutClosing(database)
        XCTAssertEqual(viewModel.commandPaletteLayer, .browseTables(database: client.prodDatabase))
        XCTAssertEqual(client.tableLoads, 0)

        viewModel.setCommandPaletteText("events")
        let table = try item(viewModel) {
            if case let .table(table) = $0 { return table.name == "events" }
            return false
        }
        viewModel.selectCommandPaletteItem(table)
        await settle()

        XCTAssertFalse(viewModel.isCommandPalettePresented)
        XCTAssertEqual(viewModel.selectedProfileID, client.prod.id)
        XCTAssertEqual(viewModel.selectedDatabase, client.prodDatabase)
        XCTAssertEqual(viewModel.selectedTable?.name, "events")
        XCTAssertEqual(client.databaseLoads, 0, "warm palette route must not refetch a database catalog")
        XCTAssertEqual(client.tableLoads, 0, "warm table catalog must stay cache-only")
        XCTAssertEqual(client.pageBrowses, 1)
    }

    func testDirectConnectionPrefixAndBackspaceTraverseTheBrowseStages() async throws {
        let (viewModel, client) = await makeViewModel()
        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText("conn:prod")
        XCTAssertEqual(viewModel.commandPaletteLayer, .connections)

        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == "prod" }
            return false
        })
        XCTAssertEqual(viewModel.commandPaletteLayer, .browseDatabases(profileID: client.prod.id))

        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        })
        XCTAssertEqual(viewModel.commandPaletteLayer, .browseTables(database: client.prodDatabase))

        XCTAssertTrue(viewModel.commandPaletteBackspaceOnEmpty())
        XCTAssertEqual(viewModel.commandPaletteLayer, .browseDatabases(profileID: client.prod.id))
        XCTAssertTrue(viewModel.commandPaletteBackspaceOnEmpty())
        XCTAssertEqual(viewModel.commandPaletteLayer, .connections)
        XCTAssertTrue(viewModel.commandPaletteBackspaceOnEmpty())
        XCTAssertEqual(viewModel.commandPaletteLayer, .default)
        XCTAssertFalse(viewModel.commandPaletteBackspaceOnEmpty())
    }

    func testColdCatalogsLoadAutomaticallyWhenEachPaletteLayerIsEntered() async throws {
        let (viewModel, client) = await makeViewModel(warmDatabases: [], warmTables: [])
        viewModel.showCommandPalette()
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == client.prod.id }
            return false
        })
        await settle()

        viewModel.setCommandPaletteText("tenant")
        XCTAssertEqual(client.databaseLoads, 1)
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["tenant_prod"])

        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        })
        await settle()
        viewModel.setCommandPaletteText("events")
        await settle()
        XCTAssertEqual(client.tableLoads, 1)
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["events"])
    }

    func testPaletteTableLayerWithIdleSidebarStateLoadsWithoutMutatingSidebar() async throws {
        let (viewModel, client) = await makeViewModel(
            warmTables: []
        )
        XCTAssertEqual(viewModel.tablesState, .idle)

        try enterPaletteTableLayer(viewModel, client: client)
        XCTAssertEqual(viewModel.tablesState, .idle, "palette preview must not mutate the sidebar state")
        await settle()
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["events", "users"])

        viewModel.setCommandPaletteText("events")
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["events"])
        XCTAssertEqual(client.databaseLoads, 0, "palette entry/filtering must not request databases")
        XCTAssertEqual(client.tableRequests, 1, "a cold palette table catalog should load automatically")
        XCTAssertEqual(client.tableLoads, 1)
        XCTAssertEqual(client.pageBrowses, 0)
    }

    func testPaletteTableLayerWithLoadingSidebarStateJoinsExistingLoad() async throws {
        let gate = CommandPaletteCatalogGate()
        let (viewModel, client) = await makeViewModel(
            warmTables: [],
            cachedTableMisses: ["prod:tenant_prod"],
            tableCatalogGate: gate
        )
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await gate.waitUntilEntered()
        XCTAssertEqual(viewModel.tablesState, .loading)

        let tableRequestsBeforePalette = client.tableRequests
        let tableLoadsBeforePalette = client.tableLoads
        try enterPaletteTableLayer(viewModel, client: client)
        XCTAssertEqual(viewModel.tablesState, .loading, "palette preview must not replace an in-flight sidebar load")
        XCTAssertTrue(viewModel.commandPaletteCatalogIsLoading)

        viewModel.setCommandPaletteText("events")
        XCTAssertTrue(viewModel.commandPaletteResults.items.isEmpty)
        XCTAssertEqual(client.databaseLoads, 0, "palette entry/filtering must not request databases")
        XCTAssertEqual(client.tableRequests, tableRequestsBeforePalette, "palette entry/filtering must not duplicate the sidebar request")
        XCTAssertEqual(client.tableLoads, tableLoadsBeforePalette, "palette entry/filtering must not start another catalog load")
        XCTAssertEqual(client.pageBrowses, 0)

        await gate.open()
        await waitForTableState(viewModel, .loaded(client.prodTables))
        await settle()
        XCTAssertFalse(viewModel.commandPaletteCatalogIsLoading)
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["events"])
    }

    func testPaletteTableLayerWithFailedSidebarStateRetriesAndShowsError() async throws {
        let gate = CommandPaletteCatalogGate()
        let failure = ExplorerClientError.connection(message: "sidebar catalog unavailable")
        let (viewModel, client) = await makeViewModel(
            warmTables: [],
            cachedTableMisses: ["prod:tenant_prod"],
            tableCatalogGate: gate,
            tableCatalogFailure: failure
        )
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await gate.waitUntilEntered()
        XCTAssertEqual(viewModel.tablesState, .loading)

        await gate.open()
        await waitForTableState(viewModel, .failed("sidebar catalog unavailable"))
        let tableRequestsBeforePalette = client.tableRequests
        let tableLoadsBeforePalette = client.tableLoads

        try enterPaletteTableLayer(viewModel, client: client)
        XCTAssertEqual(viewModel.tablesState, .failed("sidebar catalog unavailable"))
        await settle()
        XCTAssertEqual(client.tableRequests, tableRequestsBeforePalette + 1)
        XCTAssertEqual(client.tableLoads, tableLoadsBeforePalette)
        XCTAssertEqual(viewModel.commandPaletteCatalogFailureMessage, "sidebar catalog unavailable")

        viewModel.setCommandPaletteText("events")
        XCTAssertTrue(viewModel.commandPaletteResults.items.isEmpty)
        XCTAssertEqual(client.databaseLoads, 0, "palette entry/filtering must not request databases")
        XCTAssertEqual(client.tableRequests, tableRequestsBeforePalette + 1)
        XCTAssertEqual(client.tableLoads, tableLoadsBeforePalette)
        XCTAssertEqual(client.pageBrowses, 0)
    }

    func testPaletteUsesInactiveProdContextWhenActiveSidebarShowsLoadedStaging() async throws {
        let (viewModel, client) = await makeViewModel(
            warmTables: [],
            cachedTableMisses: ["prod:tenant_prod", "staging:tenant_staging"]
        )
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await waitForTableState(viewModel, .loaded(client.prodTables))
        let prodContextID = viewModel.activeContextID

        viewModel.addContext()
        viewModel.select(profile: client.staging)
        viewModel.select(database: client.stagingDatabase)
        await waitForTableState(viewModel, .loaded(client.stagingTables))
        XCTAssertNotEqual(viewModel.activeContextID, prodContextID)
        XCTAssertEqual(viewModel.selectedDatabase, client.stagingDatabase)
        XCTAssertEqual(viewModel.tablesState, .loaded(client.stagingTables))

        let tableRequestsBeforePalette = client.tableRequests
        let tableLoadsBeforePalette = client.tableLoads
        try enterPaletteTableLayer(viewModel, client: client)
        XCTAssertEqual(viewModel.selectedDatabase, client.stagingDatabase, "palette preview must not switch the active context")
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["events", "users"])
        XCTAssertFalse(viewModel.commandPaletteResults.items.contains {
            if case .loadTableCatalog = $0.destination { return true }
            return false
        })
        XCTAssertFalse(viewModel.commandPaletteResults.items.contains { $0.title == "audit_log" }, "palette must not leak active staging tables")
        XCTAssertEqual(client.databaseLoads, 0)
        XCTAssertEqual(client.tableRequests, tableRequestsBeforePalette, "palette must reuse the inactive prod context")
        XCTAssertEqual(client.tableLoads, tableLoadsBeforePalette)
        XCTAssertEqual(client.pageBrowses, 0)
    }

    func testFilteringInactiveContextFallbackToNoMatchesStaysEmptyWithoutRequests() async throws {
        let (viewModel, client) = await makeViewModel(
            warmTables: [],
            cachedTableMisses: ["prod:tenant_prod", "staging:tenant_staging"]
        )
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await waitForTableState(viewModel, .loaded(client.prodTables))

        viewModel.addContext()
        viewModel.select(profile: client.staging)
        viewModel.select(database: client.stagingDatabase)
        await waitForTableState(viewModel, .loaded(client.stagingTables))
        let tableRequestsBeforePalette = client.tableRequests
        let tableLoadsBeforePalette = client.tableLoads

        try enterPaletteTableLayer(viewModel, client: client)
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["events", "users"])
        viewModel.setCommandPaletteText("does-not-exist")

        XCTAssertTrue(viewModel.commandPaletteResults.items.isEmpty)
        XCTAssertFalse(viewModel.commandPaletteResults.items.contains {
            if case .loadTableCatalog = $0.destination { return true }
            return false
        })
        XCTAssertEqual(client.databaseLoads, 0)
        XCTAssertEqual(client.tableRequests, tableRequestsBeforePalette, "filtering a fallback catalog must stay in memory")
        XCTAssertEqual(client.tableLoads, tableLoadsBeforePalette)
        XCTAssertEqual(client.pageBrowses, 0)
    }

    func testPaletteImmediatelyListsTableCatalogLoadedByNormalDatabaseSelection() async throws {
        let (viewModel, client) = await makeViewModel(warmTables: [])

        // The ordinary sidebar/database path performs the one table-catalog
        // request and makes that catalog available to all later UI surfaces.
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await settle()
        XCTAssertEqual(viewModel.tablesState, .loaded(client.prodTables))
        XCTAssertEqual(client.tableRequests, 1)
        XCTAssertEqual(client.tableLoads, 1)

        viewModel.showCommandPalette()
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == client.prod.id }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        })

        XCTAssertEqual(viewModel.commandPaletteLayer, .browseTables(database: client.prodDatabase))
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["events", "users"])
        XCTAssertFalse(viewModel.commandPaletteResults.items.contains {
            if case .loadTableCatalog = $0.destination { return true }
            return false
        })
        XCTAssertEqual(client.tableRequests, 1, "opening a warm palette table layer must not request the catalog again")
        XCTAssertEqual(client.tableLoads, 1, "opening a warm palette table layer must not fetch the catalog again")
    }

    func testPaletteCacheTakesPrecedenceOverDifferentVisibleSidebarCatalogAndFilteringStaysLocal() async throws {
        let cachedTable = ExplorerTable(database: ExplorerDatabase(profileID: "prod", name: "tenant_prod"), name: "cached_events")
        let (viewModel, client) = await makeViewModel(
            warmTables: [],
            cachedTableOverrides: ["prod:tenant_prod": [cachedTable]]
        )
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await settle()

        // The visible sidebar has a deliberately different catalog. The
        // shared cache must win whenever it is available.
        XCTAssertEqual(viewModel.tablesState, .loaded(client.prodTables))
        XCTAssertEqual(client.tableRequests, 1)
        XCTAssertEqual(client.tableLoads, 1)

        viewModel.showCommandPalette()
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == client.prod.id }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        })

        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["cached_events"])
        XCTAssertFalse(viewModel.commandPaletteResults.items.contains {
            if case .loadTableCatalog = $0.destination { return true }
            return false
        })

        // Filtering is an in-memory operation over the winning cache and
        // cannot turn a keystroke into another catalog request.
        viewModel.setCommandPaletteText("cached")
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["cached_events"])
        XCTAssertEqual(client.tableRequests, 1)
        XCTAssertEqual(client.tableLoads, 1)
    }

    func testPaletteUsesLoadedSidebarTablesWhenClientCatalogCacheWasEvicted() async throws {
        let (viewModel, client) = await makeViewModel(
            warmTables: [],
            cachedTableMisses: ["prod:tenant_prod"]
        )
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await settle()
        XCTAssertEqual(viewModel.tablesState, .loaded(client.prodTables))
        XCTAssertEqual(client.tableRequests, 1)
        XCTAssertEqual(client.tableLoads, 1)

        viewModel.showCommandPalette()
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == client.prod.id }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        })

        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["events", "users"])
        XCTAssertFalse(viewModel.commandPaletteResults.items.contains {
            if case .loadTableCatalog = $0.destination { return true }
            return false
        })
        XCTAssertEqual(client.tableRequests, 1, "palette must reuse the loaded sidebar state after an engine-cache eviction")
        XCTAssertEqual(client.tableLoads, 1)
    }

    func testPaletteReusesMatchingNonActiveContextTableCatalogWithoutRequest() async throws {
        let (viewModel, client) = await makeViewModel(
            warmTables: [],
            cachedTableMisses: ["prod:tenant_prod"]
        )
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await settle()
        let loadedContextID = viewModel.activeContextID
        XCTAssertEqual(viewModel.tablesState, .loaded(client.prodTables))
        XCTAssertEqual(client.tableRequests, 1)
        XCTAssertEqual(client.tableLoads, 1)

        // Put the matching database in a background tab. The palette is now
        // opened from a blank active tab, so only the non-active context can
        // satisfy the fallback.
        viewModel.addContext()
        XCTAssertNotEqual(viewModel.activeContextID, loadedContextID)
        XCTAssertNil(viewModel.selectedProfileID)
        XCTAssertEqual(client.tableRequests, 1)

        viewModel.showCommandPalette()
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == client.prod.id }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        })

        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["events", "users"])
        viewModel.setCommandPaletteText("users")
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["users"])
        XCTAssertEqual(client.tableRequests, 1, "filtering a non-active context fallback must not request its catalog")

        let table = try item(viewModel) {
            if case let .table(table) = $0 { return table.name == "users" }
            return false
        }
        viewModel.selectCommandPaletteItem(table)
        await settle()

        XCTAssertFalse(viewModel.isCommandPalettePresented)
        XCTAssertNotEqual(viewModel.activeContextID, loadedContextID, "Quick Jump opens a fresh tab")
        XCTAssertEqual(viewModel.contexts.count, 3)
        XCTAssertEqual(viewModel.selectedTable?.name, "users")
        XCTAssertEqual(client.tableRequests, 2, "the new tab owns its table catalog load")
        XCTAssertEqual(client.tableLoads, 1)
        XCTAssertEqual(client.pageBrowses, 1)
    }

    func testPaletteKeepsAnEmptyLoadedSidebarCatalogEmptyAfterClientCacheEviction() async throws {
        let (viewModel, client) = await makeViewModel(
            warmTables: [],
            cachedTableMisses: ["prod:tenant_prod"],
            emptyTableCatalogs: ["prod:tenant_prod"]
        )
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await settle()
        XCTAssertEqual(viewModel.tablesState, .empty)
        XCTAssertEqual(client.tableRequests, 1)
        XCTAssertEqual(client.tableLoads, 1)

        viewModel.showCommandPalette()
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == client.prod.id }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        })

        XCTAssertTrue(viewModel.commandPaletteResults.items.isEmpty)
        XCTAssertEqual(client.tableRequests, 1, "an empty loaded catalog is still a known catalog")
        XCTAssertEqual(client.tableLoads, 1)
    }

    func testFilteringInvalidatesAStaleConnectionSelectionAndCatalogsStayIsolated() async throws {
        let (viewModel, client) = await makeViewModel()
        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText("connection:prod")
        let staleConnection = try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == client.prod.id }
            return false
        }

        viewModel.setCommandPaletteText("missing")
        XCTAssertTrue(viewModel.commandPaletteResults.items.isEmpty)
        viewModel.selectCommandPaletteItem(staleConnection)
        XCTAssertEqual(viewModel.commandPaletteLayer, .connections)

        viewModel.setCommandPaletteText("staging")
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == client.staging.id }
            return false
        })
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["tenant_staging"])
        XCTAssertEqual(client.databaseLoads, 0)
        XCTAssertEqual(client.tableLoads, 0)
    }

    func testContextActionsAreHiddenUntilConnectionAndDatabaseAreSelected() async throws {
        let (viewModel, client) = await makeViewModel()
        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText(">change")
        XCTAssertFalse(viewModel.commandPaletteResults.items.contains {
            if case .action(.changeDatabase) = $0.destination { return true }
            if case .action(.changeTable) = $0.destination { return true }
            return false
        })

        viewModel.dismissCommandPalette()
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await settle()
        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText(">change")
        XCTAssertTrue(viewModel.commandPaletteResults.items.contains {
            if case .action(.changeDatabase) = $0.destination { return true }
            return false
        })
        XCTAssertTrue(viewModel.commandPaletteResults.items.contains {
            if case .action(.changeTable) = $0.destination { return true }
            return false
        })
    }

    func testChangeTableUsesCurrentDatabaseAndKeepsTheSameTab() async throws {
        let (viewModel, client) = await makeViewModel()
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await settle()
        viewModel.select(table: client.prodTables[0])
        await settle()
        let contextID = viewModel.activeContextID

        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText(">change table")
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.changeTable) = $0 { return true }
            return false
        })
        XCTAssertEqual(viewModel.commandPaletteLayer, .tables(database: client.prodDatabase))
        XCTAssertEqual(viewModel.commandPaletteResults.items.map(\.title), ["events", "users"])
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .table(table) = $0 { return table.name == "users" }
            return false
        })
        await settle()
        XCTAssertEqual(viewModel.activeContextID, contextID)
        XCTAssertEqual(viewModel.selectedTable?.name, "users")
        XCTAssertEqual(viewModel.contexts.count, 1)
    }

    func testChangeDatabaseReopensSameNamedTableAndKeepsTheSameTab() async throws {
        let (viewModel, client) = await makeViewModel()
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await settle()
        viewModel.select(table: client.prodTables[0])
        await settle()
        let contextID = viewModel.activeContextID

        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText(">change database")
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.changeDatabase) = $0 { return true }
            return false
        })
        XCTAssertEqual(viewModel.commandPaletteLayer, .databases)
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.archiveDatabase }
            return false
        })
        await settle()
        XCTAssertEqual(viewModel.activeContextID, contextID)
        XCTAssertEqual(viewModel.selectedDatabase, client.archiveDatabase)
        XCTAssertEqual(viewModel.selectedTable?.name, "events")
        XCTAssertEqual(viewModel.contexts.count, 1)
    }

    func testChangeDatabaseLeavesBlankTableWhenNameIsMissing() async throws {
        let (viewModel, client) = await makeViewModel(
            emptyTableCatalogs: ["prod:archive"]
        )
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await settle()
        viewModel.select(table: client.prodTables[0])
        await settle()

        viewModel.showCommandPalette()
        viewModel.setCommandPaletteText(">change database")
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.changeDatabase) = $0 { return true }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.archiveDatabase }
            return false
        })
        await settle()
        XCTAssertEqual(viewModel.selectedDatabase, client.archiveDatabase)
        XCTAssertNil(viewModel.selectedTable)
        XCTAssertEqual(viewModel.tablesState, .empty)
    }

    func testFinalBrowseOpensAnExistingDatabaseContextInANewTab() async throws {
        let (viewModel, client) = await makeViewModel()
        viewModel.select(profile: client.prod)
        viewModel.select(database: client.prodDatabase)
        await settle()
        let existingContextID = viewModel.activeContextID
        viewModel.addContext()
        XCTAssertNotEqual(viewModel.activeContextID, existingContextID)

        viewModel.showCommandPalette()
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case .action(.browseTable) = $0 { return true }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .connection(profile) = $0 { return profile.id == client.prod.id }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        })
        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .table(table) = $0 { return table.name == "users" }
            return false
        })
        await settle()

        XCTAssertNotEqual(viewModel.activeContextID, existingContextID)
        XCTAssertEqual(viewModel.contexts.count, 3)
        XCTAssertEqual(viewModel.selectedTable?.name, "users")
        XCTAssertEqual(client.pageBrowses, 1)
    }
}
