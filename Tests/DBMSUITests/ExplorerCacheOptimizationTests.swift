@testable import DBMSUI
import Combine
import DBMSFFI
import Foundation
import XCTest

/// Fixture client whose engine-side session always confirms any probe, so a
/// revisit skips the page transfer exactly when the view model still retains
/// that page itself. Setting writes and browse calls are counted per key and
/// per table so persistence guards and LRU eviction stay observable.
private final class ExplorerCacheFakeClient: ExplorerClient, @unchecked Sendable {
    static let generation: UInt64 = 9_001

    let profile = ExplorerProfile(
        id: "cache-profile", name: "Staging", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let tenantA = ExplorerDatabase(profileID: "cache-profile", name: "tenant_a")
    let tenantB = ExplorerDatabase(profileID: "cache-profile", name: "tenant_b")

    private let lock = NSLock()
    private var tableCatalogs: [String: [ExplorerTable]] = [:]
    private var browseCountsByName: [String: Int] = [:]
    private var settings: [String: String] = [:]
    private var settingWriteCounts: [String: Int] = [:]

    init() {
        setTableCatalog(Self.makeCatalog(database: tenantA, count: 40), forDatabase: tenantA.name)
        setTableCatalog(Self.makeCatalog(database: tenantB, count: 3, prefix: "table_b"), forDatabase: tenantB.name)
    }

    private static func makeCatalog(database: ExplorerDatabase, count: Int, prefix: String = "table_a") -> [ExplorerTable] {
        (0..<count).map { ExplorerTable(database: database, name: String(format: "%@_%02d", prefix, $0)) }
    }

    func tablesA() -> [ExplorerTable] {
        lock.withLock { tableCatalogs[tenantA.name] ?? [] }
    }

    func setTableCatalog(_ tables: [ExplorerTable], forDatabase databaseName: String) {
        lock.withLock { tableCatalogs[databaseName] = tables }
    }

    func browseCount(tableName: String) -> Int {
        lock.withLock { browseCountsByName[tableName] ?? 0 }
    }

    var totalBrowseCount: Int {
        lock.withLock { browseCountsByName.values.reduce(0, +) }
    }

    func settingWriteCount(key: String) -> Int {
        lock.withLock { settingWriteCounts[key] ?? 0 }
    }

    func profiles() async throws -> [ExplorerProfile] { [profile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(profileID: String, query: String, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [tenantA, tenantB], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        database == tenantA.name ? tenantA : (database == tenantB.name ? tenantB : nil)
    }
    func tables(in database: ExplorerDatabase, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: lock.withLock { tableCatalogs[database.name] ?? [] }, hasMore: false)
    }
    func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) async throws -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")],
            rows: [["1"]],
            offset: request.offset,
            hasMore: false,
            schemaGeneration: Self.generation
        )
    }
    func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, sessionID: String, refresh: Bool) async throws -> ExplorerTableSnapshot {
        lock.withLock { browseCountsByName[table.name, default: 0] += 1 }
        return try await browse(table: table, request: request, refresh: refresh)
    }
    func probeTableSession(sessionID: String, table: ExplorerTable, request: ExplorerTableBrowseRequest) async throws -> UInt64? {
        Self.generation
    }
    func readAppSetting(key: String) async throws -> String? {
        lock.withLock { settings[key] }
    }
    func writeAppSetting(key: String, value: String) async throws {
        lock.withLock {
            settings[key] = value
            settingWriteCounts[key, default: 0] += 1
        }
    }
}

@MainActor
private final class ExplorerCacheHarness {
    func settle() async {
        for _ in 0..<20 { await Task.yield() }
    }

    func makeConnectedViewModel(_ client: ExplorerCacheFakeClient, database: ExplorerDatabase? = nil) async -> ExplorerViewModel {
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        if let database { viewModel.select(database: database) }
        await settle()
        return viewModel
    }
}

@MainActor
final class FilteredTablesCacheTests: XCTestCase {
    private let harness = ExplorerCacheHarness()

    func testFilterResultsTrackCatalogAndQueryMutationsIdentically() async {
        let client = ExplorerCacheFakeClient()
        let viewModel = await harness.makeConnectedViewModel(client, database: client.tenantA)

        XCTAssertEqual(viewModel.filteredTables.map(\.name), client.tablesA().map(\.name))

        viewModel.tableSearchText = "table_a_1"
        XCTAssertEqual(
            viewModel.filteredTables.map(\.name),
            (10..<20).map { String(format: "table_a_%02d", $0) },
            "prefix matches keep catalog order"
        )

        let replacement = Array(client.tablesA().prefix(12))
        client.setTableCatalog(replacement, forDatabase: client.tenantA.name)
        viewModel.loadTables(in: client.tenantA, refresh: true)
        await harness.settle()

        XCTAssertEqual(
            viewModel.filteredTables.map(\.name),
            ["table_a_10", "table_a_11"],
            "the same query must reflect the reloaded catalog"
        )

        viewModel.tableSearchText = ""
        XCTAssertEqual(viewModel.filteredTables.map(\.name), replacement.map(\.name))

        viewModel.tableSearchText = "no_such_table_here"
        XCTAssertTrue(viewModel.filteredTables.isEmpty)
    }
}

@MainActor
final class RetainedSnapshotLRUTests: XCTestCase {
    private let harness = ExplorerCacheHarness()

    func testVisitingBeyondTheCapEvictsTheLeastRecentlyUsedTable() async {
        let client = ExplorerCacheFakeClient()
        let viewModel = await harness.makeConnectedViewModel(client, database: client.tenantA)
        let tables = client.tablesA()
        XCTAssertEqual(tables.count, 40)

        for table in tables.prefix(34) {
            viewModel.select(table: table)
            await harness.settle()
        }
        XCTAssertEqual(
            (2..<34).map { client.browseCount(tableName: tables[$0].name) },
            Array(repeating: 1, count: 32),
            "warmup fetches every visited table exactly once"
        )

        // t00/t01 fell out of the 32-entry cap during warmup; t02..t33 are
        // retained with t02 least recently used.
        let oldestRetained = tables[2]
        let browsesBeforeTouchedRevisit = client.browseCount(tableName: oldestRetained.name)
        viewModel.select(table: oldestRetained)
        await harness.settle()
        XCTAssertEqual(client.browseCount(tableName: oldestRetained.name), browsesBeforeTouchedRevisit)

        viewModel.select(table: tables[34])
        await harness.settle()
        XCTAssertEqual(client.browseCount(tableName: tables[34].name), 1)

        let browsesBeforeLRURevisit = client.browseCount(tableName: tables[3].name)
        viewModel.select(table: tables[3])
        await harness.settle()
        XCTAssertEqual(
            client.browseCount(tableName: tables[3].name),
            browsesBeforeLRURevisit + 1,
            "inserting past the cap evicted the LRU entry"
        )

        viewModel.select(table: oldestRetained)
        await harness.settle()
        XCTAssertEqual(
            client.browseCount(tableName: oldestRetained.name),
            browsesBeforeTouchedRevisit,
            "a probed hit must refresh recency so the touched entry survives the later insert"
        )
    }

    func testSwitchingDatabasesDropsTheLeftDatabaseEntries() async {
        let client = ExplorerCacheFakeClient()
        let viewModel = await harness.makeConnectedViewModel(client, database: client.tenantA)
        let visited = client.tablesA()[0]
        viewModel.select(table: visited)
        await harness.settle()
        XCTAssertEqual(client.browseCount(tableName: visited.name), 1)

        viewModel.select(database: client.tenantB)
        await harness.settle()
        viewModel.select(database: client.tenantA)
        await harness.settle()

        viewModel.select(table: visited)
        await harness.settle()
        XCTAssertEqual(
            client.browseCount(tableName: visited.name),
            2,
            "leaving the database must drop retained pages even though the engine still holds them"
        )
    }

    func testClosingATabDropsEntriesEvenThoughSiblingSessionsSurvive() async {
        let client = ExplorerCacheFakeClient()
        let viewModel = await harness.makeConnectedViewModel(client, database: client.tenantA)
        let visitedInFirstTab = client.tablesA()[0]
        viewModel.select(table: visitedInFirstTab)
        await harness.settle()
        XCTAssertEqual(client.browseCount(tableName: visitedInFirstTab.name), 1)

        viewModel.addContext()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.tenantB)
        await harness.settle()
        let secondTabID = viewModel.activeContextID

        let browsesBeforeClose = client.totalBrowseCount
        viewModel.closeContext(secondTabID)
        await harness.settle()

        XCTAssertEqual(viewModel.selectedTable, visitedInFirstTab)
        XCTAssertEqual(
            client.totalBrowseCount,
            browsesBeforeClose + 1,
            "the closed tab's profile entries die with its Rust session, so restoring the sibling tab refetches"
        )
    }
}

@MainActor
final class RecentTablesSaveGuardTests: XCTestCase {
    private let harness = ExplorerCacheHarness()

    func testReRecordingFrontTableWritesPersistedStateOnlyOnce() async throws {
        let client = ExplorerCacheFakeClient()
        let viewModel = await harness.makeConnectedViewModel(client, database: client.tenantA)
        let key = AppSettingKey.recentTables
        let firstChoice = client.tablesA()[5]

        viewModel.select(table: firstChoice)
        let writesAfterFirstRecord = try await Self.waitForRecentTablesWrites(client, atLeast: 1)
        XCTAssertEqual(writesAfterFirstRecord, 1)

        viewModel.select(table: firstChoice)
        try await Task.sleep(nanoseconds: 700_000_000)
        XCTAssertEqual(
            client.settingWriteCount(key: key),
            1,
            "re-selecting the MRU-front table must not rewrite unchanged state"
        )

        let secondChoice = client.tablesA()[6]
        viewModel.select(table: secondChoice)
        _ = try await Self.waitForRecentTablesWrites(client, atLeast: 2)
    }

    private static func waitForRecentTablesWrites(
        _ client: ExplorerCacheFakeClient,
        atLeast target: Int,
        timeout: TimeInterval = 3
    ) async throws -> Int {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            let current = client.settingWriteCount(key: AppSettingKey.recentTables)
            if current >= target { return current }
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        throw TimeoutError()
    }
}

private struct TimeoutError: Error {}

@MainActor
final class VisibilityPublishGuardTests: XCTestCase {
    private final class PublishCounter {
        var count = 0
    }

    func testRedundantVisibilityAssignmentsLeaveAutoRefreshUnchanged() {
        let viewModel = ExplorerViewModel(client: ExplorerCacheFakeClient())
        let counter = PublishCounter()
        var cancellables: Set<AnyCancellable> = []
        viewModel.objectWillChange.sink { _ in counter.count += 1 }.store(in: &cancellables)

        let autoRefreshAtRest = viewModel.autoRefresh
        viewModel.isWindowVisible = true
        viewModel.isWindowVisible = true
        XCTAssertEqual(viewModel.autoRefresh, autoRefreshAtRest, "redundant visible assignments must not touch suspension state")
        XCTAssertEqual(counter.count, 2, "@Published still announces each assignment; dependent state must be the guarded part")

        viewModel.isWindowVisible = false
        XCTAssertFalse(viewModel.autoRefresh.isWindowVisible)
        let suspendedState = viewModel.autoRefresh

        viewModel.isCellEditorPresentedForAutoRefresh = false
        XCTAssertEqual(viewModel.autoRefresh, suspendedState, "redundant cell-editor assignments must not republish autoRefresh")

        viewModel.isWindowVisible = true
        XCTAssertTrue(viewModel.autoRefresh.isWindowVisible)
        XCTAssertFalse(viewModel.autoRefresh.isCellEditorOpen)
        _ = cancellables
    }
}

@MainActor
final class TimestampColumnTypeLookupTests: XCTestCase {
    private struct WideFixtureClient: ExplorerClient {
        let profile = ExplorerProfile(
            id: "timestamp-profile", name: "Staging", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required
        )
        let database = ExplorerDatabase(profileID: "timestamp-profile", name: "tenant")
        var table: ExplorerTable { ExplorerTable(database: database, name: "wide_events") }

        static let columns = [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
            ExplorerColumn(name: "name", type: "VARCHAR(255)", isNullable: false),
            ExplorerColumn(name: "created_at", type: "DATETIME", isNullable: false),
            ExplorerColumn(name: "updated_at", type: "TIMESTAMP", isNullable: true),
            ExplorerColumn(name: "archived_on", type: "DATE", isNullable: true),
            ExplorerColumn(name: "epoch_value", type: "BIGINT", isNullable: true),
            ExplorerColumn(name: "payload", type: "TEXT", isNullable: true),
        ]

        func profiles() async throws -> [ExplorerProfile] { [profile] }
        func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
        func delete(profileID: String) async throws {}
        func test(profile: ExplorerProfileDraft) async throws {}
        func searchDatabases(profileID: String, query: String, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
            .init(items: [database], hasMore: false)
        }
        func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
        func tables(in database: ExplorerDatabase, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerTable> {
            .init(items: [table], hasMore: false)
        }
        func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) async throws -> ExplorerTableSnapshot {
            ExplorerTableSnapshot(
                table: table,
                columns: Self.columns,
                cells: [[.signedInteger(1), .text("first", truncated: false), .dateTime("2024-05-01 10:00:00"), .null, .date("2024-05-01"), .signedInteger(1_715_000_000), .text("body", truncated: false)]],
                offset: request.offset,
                hasMore: false
            )
        }
    }

    /// Replicates the pre-dictionary resolution path so the cached lookup can
    /// be compared against direct computation column by column.
    private func legacyEffectiveModes(
        columns: [ExplorerColumn],
        table: ExplorerTable,
        viewModel: ExplorerViewModel
    ) -> [TimestampDisplayMode?] {
        columns.map { column in
            let type = columns.first(where: { $0.name == column.name })?.type ?? ""
            guard TimestampFormatter.kind(ofColumnType: type) != nil else { return nil }
            return viewModel.timestampModes[ExplorerViewModel.timestampKey(column: column.name, table: table)]
                ?? viewModel.defaultTimestampMode
        }
    }

    private func currentModes(
        columns: [ExplorerColumn],
        table: ExplorerTable,
        viewModel: ExplorerViewModel
    ) -> [TimestampDisplayMode?] {
        columns.map { viewModel.effectiveTimestampMode(forColumn: $0.name, ofTable: table) }
    }

    func testWideSchemaModesMatchDirectComputationWithOverrides() async throws {
        let client = WideFixtureClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        viewModel.select(table: client.table)
        for _ in 0..<10 { await Task.yield() }

        XCTAssertEqual(
            currentModes(columns: WideFixtureClient.columns, table: client.table, viewModel: viewModel),
            legacyEffectiveModes(columns: WideFixtureClient.columns, table: client.table, viewModel: viewModel)
        )

        viewModel.setTimestampMode(.utc, forColumn: "created_at", ofTable: client.table)
        viewModel.setTimestampMode(.utc, forColumn: "updated_at", ofTable: client.table)
        XCTAssertEqual(
            currentModes(columns: WideFixtureClient.columns, table: client.table, viewModel: viewModel),
            legacyEffectiveModes(columns: WideFixtureClient.columns, table: client.table, viewModel: viewModel),
            "per-column overrides must resolve identically through the cached types"
        )

        viewModel.setDefaultTimestampMode(.local)
        XCTAssertEqual(
            currentModes(columns: WideFixtureClient.columns, table: client.table, viewModel: viewModel),
            legacyEffectiveModes(columns: WideFixtureClient.columns, table: client.table, viewModel: viewModel)
        )
        XCTAssertEqual(currentModes(columns: [], table: client.table, viewModel: viewModel), [])
    }

    func testMissingSnapshotFallsBackToNoTimestampColumns() {
        let client = WideFixtureClient()
        let viewModel = ExplorerViewModel(client: client)
        for column in WideFixtureClient.columns {
            XCTAssertNil(viewModel.effectiveTimestampMode(forColumn: column.name, ofTable: client.table))
        }
    }
}

@MainActor
final class ScratchpadTypedLocatorTests: XCTestCase {
    private struct TypedEventsClient: ExplorerClient {
        let profile = ExplorerProfile(
            id: "scratchpad-typed", name: "Prod", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required
        )
        let database = ExplorerDatabase(profileID: "scratchpad-typed", name: "tenant")
        var table: ExplorerTable { ExplorerTable(database: database, name: "events") }

        static let columns = [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
            ExplorerColumn(name: "status", type: "VARCHAR", isNullable: true),
        ]
        static let cells: [[ExplorerTableCell]] = [
            [.signedInteger(7), .text("paid", truncated: false)],
            [.null, .text("open", truncated: false)],
            [.signedInteger(12), .text("void", truncated: false)],
        ]

        func profiles() async throws -> [ExplorerProfile] { [profile] }
        func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
        func delete(profileID: String) async throws {}
        func test(profile: ExplorerProfileDraft) async throws {}
        func searchDatabases(profileID: String, query: String, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
            .init(items: [database], hasMore: false)
        }
        func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
        func tables(in database: ExplorerDatabase, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerTable> {
            .init(items: [table], hasMore: false)
        }
        func browse(table: ExplorerTable, request: ExplorerTableBrowseRequest, refresh: Bool) async throws -> ExplorerTableSnapshot {
            ExplorerTableSnapshot(
                table: table,
                columns: Self.columns,
                cells: Self.cells,
                offset: request.offset,
                hasMore: false
            )
        }
    }

    private func makeViewModel() async -> ExplorerViewModel {
        let client = TypedEventsClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        viewModel.select(table: client.table)
        try? await Task.sleep(for: .milliseconds(50))
        return viewModel
    }

    private func entry(pkValue: String) -> ScratchpadEntry {
        ScratchpadEntry(
            tableName: "events",
            columnName: "status",
            value: "paid",
            isNullValue: false,
            capturedAt: Date(timeIntervalSince1970: 10),
            provenance: .init(
                profileID: "scratchpad-typed",
                databaseName: "tenant",
                primaryKeyValues: [ExplorerPrimaryKeyValue(column: "id", value: pkValue)]
            )
        )
    }

    func testIntegerPrimaryKeyRowIsLocatedInsideTypedCells() async {
        let viewModel = await makeViewModel()
        guard let snapshot = viewModel.loadedSnapshot else { return XCTFail("expected typed snapshot") }
        XCTAssertEqual(snapshot.cells[0][0], .signedInteger(7))

        viewModel.navigateToScratchpadEntry(entry(pkValue: "7"))

        let request = viewModel.scratchpadRowSelectionRequest
        XCTAssertEqual(request?.tableName, "events")
        XCTAssertEqual(request?.row, 0)
    }

    func testNullPrimaryKeyCellStillMatchesNULLProvenanceValue() async {
        let viewModel = await makeViewModel()

        viewModel.navigateToScratchpadEntry(entry(pkValue: "NULL"))

        let request = viewModel.scratchpadRowSelectionRequest
        XCTAssertEqual(request?.row, 1, ".null PK cells keep matching the canonical NULL spelling")
    }

    func testUnknownPrimaryKeyFallsBackToEqualityFilters() async {
        let viewModel = await makeViewModel()

        viewModel.navigateToScratchpadEntry(entry(pkValue: "404"))

        XCTAssertNil(viewModel.scratchpadRowSelectionRequest)
        XCTAssertTrue(viewModel.filterRows.contains { $0.column == "id" && $0.value == "404" })
    }
}
