import Foundation
import XCTest
@testable import DBMSUI
import DBMSFFI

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
    private let emptyTableCatalogDatabaseIDs: Set<String>
    private var databaseCatalogLoadCount = 0
    private var tableCatalogLoadCount = 0
    private var tableCatalogRequestCount = 0
    private var pageBrowseCount = 0

    init(
        warmDatabases: Set<String> = [],
        warmTables: Set<String> = [],
        cachedTableMisses: Set<String> = [],
        emptyTableCatalogs: Set<String> = []
    ) {
        warmDatabaseProfileIDs = warmDatabases
        warmTableDatabaseIDs = warmTables
        cachedTableMissDatabaseIDs = cachedTableMisses
        emptyTableCatalogDatabaseIDs = emptyTableCatalogs
    }

    var prodDatabase: ExplorerDatabase { ExplorerDatabase(profileID: prod.id, name: "tenant_prod") }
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
        return ExplorerCatalogResult(items: tables(for: database), hasMore: false)
    }

    func cachedTables(in database: ExplorerDatabase) -> ExplorerCatalogResult<ExplorerTable>? {
        guard
            !cachedTableMissDatabaseIDs.contains(database.id),
            lock.withLock({ warmTableDatabaseIDs.contains(database.id) })
        else { return nil }
        return ExplorerCatalogResult(items: tables(for: database), hasMore: false)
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
        case prod.id: [prodDatabase]
        case staging.id: [stagingDatabase]
        default: []
        }
    }

    private func tables(for database: ExplorerDatabase) -> [ExplorerTable] {
        if emptyTableCatalogDatabaseIDs.contains(database.id) { return [] }
        return switch database {
        case prodDatabase: prodTables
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
        emptyTableCatalogs: Set<String> = []
    ) async -> (ExplorerViewModel, CommandPaletteBrowseClient) {
        let client = CommandPaletteBrowseClient(
            warmDatabases: warmDatabases,
            warmTables: warmTables,
            cachedTableMisses: cachedTableMisses,
            emptyTableCatalogs: emptyTableCatalogs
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

    func testColdCatalogsDoNotLoadUntilTheirExplicitRowsAreCommitted() async throws {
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

        viewModel.setCommandPaletteText("tenant")
        XCTAssertEqual(client.databaseLoads, 0)
        let loadDatabases = try item(viewModel) {
            if case let .loadDatabaseCatalog(profileID) = $0 { return profileID == client.prod.id }
            return false
        }
        viewModel.selectCommandPaletteItem(loadDatabases)
        await settle()
        XCTAssertEqual(client.databaseLoads, 1)

        viewModel.selectCommandPaletteItem(try item(viewModel) {
            if case let .database(database) = $0 { return database == client.prodDatabase }
            return false
        })
        viewModel.setCommandPaletteText("events")
        XCTAssertEqual(client.tableLoads, 0)
        let loadTables = try item(viewModel) {
            if case let .loadTableCatalog(database) = $0 { return database == client.prodDatabase }
            return false
        }
        viewModel.selectCommandPaletteItem(loadTables)
        await settle()
        XCTAssertEqual(client.tableLoads, 1)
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

    func testFinalBrowseActivatesAnExistingDatabaseContextInsteadOfDuplicatingIt() async throws {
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

        XCTAssertEqual(viewModel.activeContextID, existingContextID)
        XCTAssertEqual(viewModel.contexts.count, 2)
        XCTAssertEqual(viewModel.selectedTable?.name, "users")
        XCTAssertEqual(client.pageBrowses, 1)
    }
}
