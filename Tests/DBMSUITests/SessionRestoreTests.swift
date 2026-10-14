@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

private actor RestoreCatalogGate {
    private var isOpen = false

    func wait() async {
        guard !isOpen else { return }
        await withCheckedContinuation { continuation in
            waiters.append(continuation)
        }
    }

    func open() {
        isOpen = true
        let pending = waiters
        waiters.removeAll()
        pending.forEach { $0.resume() }
    }

    private var waiters: [CheckedContinuation<Void, Never>] = []
}

private final class SessionRestoreFixtureClient: ExplorerClient, @unchecked Sendable {
    struct BrowseCall: Equatable {
        let sessionID: String
        let tableID: String
        let offset: Int
        let refresh: Bool
    }

    private let lock = NSLock()
    private var settings: [String: String]
    private var browseCalls: [BrowseCall] = []
    private let profile: ExplorerProfile
    private let databases: [ExplorerDatabase]
    private let tables: [ExplorerTable]
    private let tableCatalogGate: RestoreCatalogGate?
    private let profileLoadFails: Bool

    init(
        profile: ExplorerProfile,
        databases: [ExplorerDatabase],
        tables: [ExplorerTable],
        settings: [String: String] = [:],
        tableCatalogGate: RestoreCatalogGate? = nil,
        profileLoadFails: Bool = false
    ) {
        self.profile = profile
        self.databases = databases
        self.tables = tables
        self.settings = settings
        self.tableCatalogGate = tableCatalogGate
        self.profileLoadFails = profileLoadFails
    }

    func storedSetting(_ key: String) -> String? {
        lock.withLock { settings[key] }
    }

    func seedSetting(_ key: String, _ value: String) {
        lock.withLock { settings[key] = value }
    }

    var allBrowseCalls: [BrowseCall] {
        lock.withLock { browseCalls }
    }

    func profiles() async throws -> [ExplorerProfile] {
        if profileLoadFails { throw ExplorerClientError.operation(message: "profile load failed") }
        return [profile]
    }
    func save(profile draft: ExplorerProfileDraft) async throws -> ExplorerProfile { profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}

    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: databases, hasMore: false)
    }

    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        databases.first(where: { $0.name == database })
    }

    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        await tableCatalogGate?.wait()
        return .init(items: tables.filter { $0.database == database }, hasMore: false)
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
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
        lock.withLock {
            browseCalls.append(
                BrowseCall(
                    sessionID: sessionID,
                    tableID: table.id,
                    offset: request.offset,
                    refresh: refresh
                )
            )
        }
        return try await browse(table: table, request: request, refresh: refresh)
    }

    func readAppSetting(key: String) async throws -> String? {
        lock.withLock { settings[key] }
    }

    func writeAppSetting(key: String, value: String) async throws {
        lock.withLock { settings[key] = value }
    }
}

@MainActor
final class SessionRestoreTests: XCTestCase {
    private let profile = ExplorerProfile(
        id: "profile-1",
        name: "Production",
        host: "db.example.test",
        port: 3306,
        username: "reader",
        accessMode: .readOnly,
        tlsMode: .preferred
    )

    private func makeFixtures(
        tableCatalogGate: RestoreCatalogGate? = nil
    ) -> (SessionRestoreFixtureClient, ExplorerDatabase, ExplorerTable, ExplorerTable) {
        let firstDatabase = ExplorerDatabase(profileID: profile.id, name: "tenant_a")
        let secondDatabase = ExplorerDatabase(profileID: profile.id, name: "tenant_b")
        let firstTable = ExplorerTable(database: firstDatabase, name: "orders")
        let secondTable = ExplorerTable(database: secondDatabase, name: "customers")
        let client = SessionRestoreFixtureClient(
            profile: profile,
            databases: [firstDatabase, secondDatabase],
            tables: [firstTable, secondTable],
            tableCatalogGate: tableCatalogGate
        )
        return (client, firstDatabase, firstTable, secondTable)
    }

    private func savedSessionJSON(tabs: [SavedSessionTab], activeIndex: Int) -> String {
        SavedSession(tabs: tabs, activeTabIndex: activeIndex).encodedJSON().unsafelyUnwrapped
    }

    func testResumeRestoresTabsAndRunsFreshQueries() async throws {
        let (client, firstDatabase, firstTable, secondTable) = makeFixtures()
        client.seedSetting(
            AppSettingKey.savedSession,
            savedSessionJSON(
                tabs: [
                    SavedSessionTab(profileID: profile.id, databaseName: firstDatabase.name, tableName: firstTable.name),
                    SavedSessionTab(profileID: profile.id, databaseName: secondTable.database.name, tableName: secondTable.name),
                ],
                activeIndex: 1
            )
        )
        let viewModel = ExplorerViewModel(client: client)

        await viewModel.loadProfiles()
        await viewModel.restoreLastSessionIfEnabled()

        XCTAssertEqual(viewModel.contexts.count, 2)
        XCTAssertEqual(viewModel.contexts.firstIndex(where: { $0.id == viewModel.activeContextID }), 1)
        XCTAssertEqual(viewModel.activeContext.selectedTable, secondTable)
        XCTAssertEqual(viewModel.selectedTable, secondTable)

        let expectedTables = Set([firstTable.id, secondTable.id])
        let calls = try await Self.waitUntil { () -> [SessionRestoreFixtureClient.BrowseCall]? in
            let all = client.allBrowseCalls
            return Set(all.map(\.tableID)) == expectedTables ? all : nil
        }
        let activeSnapshot = try await Self.waitUntil { () -> ExplorerTableSnapshot? in
            guard case let .loaded(snapshot) = viewModel.tableState else { return nil }
            return snapshot
        }
        XCTAssertEqual(activeSnapshot.table, secondTable)
        XCTAssertTrue(calls.allSatisfy { $0.refresh == false && $0.offset == 0 })
        XCTAssertEqual(calls.first(where: { $0.tableID == secondTable.id })?.sessionID, viewModel.activeContextID.uuidString)
    }

    func testActivatingTabDuringRestoreInstallsItsSavedTableAndPage() async throws {
        let gate = RestoreCatalogGate()
        let (client, firstDatabase, firstTable, secondTable) = makeFixtures(tableCatalogGate: gate)
        client.seedSetting(
            AppSettingKey.savedSession,
            savedSessionJSON(
                tabs: [
                    SavedSessionTab(profileID: profile.id, databaseName: firstDatabase.name, tableName: firstTable.name),
                    SavedSessionTab(profileID: profile.id, databaseName: secondTable.database.name, tableName: secondTable.name),
                ],
                activeIndex: 1
            )
        )
        let viewModel = ExplorerViewModel(client: client)

        await viewModel.loadProfiles()
        let restoreTask = Task { @MainActor in
            await viewModel.restoreLastSessionIfEnabled()
        }
        _ = try await Self.waitUntil { () -> Bool? in
            guard viewModel.contexts.count == 2,
                  viewModel.contexts.allSatisfy({ $0.tablesState == .loading })
            else { return nil }
            return true
        }

        // The first tab is still resolving its catalog when the user opens
        // it. Its completion must update the shell, not only its context.
        viewModel.activateContext(at: 0)
        await gate.open()
        await restoreTask.value

        XCTAssertEqual(viewModel.activeContext.selectedTable, firstTable)
        XCTAssertEqual(viewModel.selectedTable, firstTable)
        let snapshot = try await Self.waitUntil { () -> ExplorerTableSnapshot? in
            guard case let .loaded(snapshot) = viewModel.tableState else { return nil }
            return snapshot
        }
        XCTAssertEqual(snapshot.table, firstTable)
        XCTAssertEqual(snapshot.rows, [["1"]])
    }

    func testFreshModeKeepsSingleBlankTab() async throws {
        let (client, _, _, _) = makeFixtures()
        client.seedSetting(AppSettingKey.startupMode, StartupMode.fresh.rawValue)
        client.seedSetting(
            AppSettingKey.savedSession,
            savedSessionJSON(tabs: [SavedSessionTab(profileID: profile.id, databaseName: "tenant_a", tableName: "orders")], activeIndex: 0)
        )
        let viewModel = ExplorerViewModel(client: client)

        await viewModel.loadProfiles()
        await viewModel.restoreLastSessionIfEnabled()

        XCTAssertEqual(viewModel.contexts.count, 1)
        XCTAssertNil(viewModel.selectedProfileID)
        XCTAssertTrue(client.allBrowseCalls.isEmpty)
    }

    func testMissingSavedSessionLeavesSingleBlankTab() async throws {
        let (client, _, _, _) = makeFixtures()
        let viewModel = ExplorerViewModel(client: client)

        await viewModel.loadProfiles()
        await viewModel.restoreLastSessionIfEnabled()

        XCTAssertEqual(viewModel.contexts.count, 1)
        XCTAssertNil(viewModel.selectedProfileID)
        XCTAssertTrue(client.allBrowseCalls.isEmpty)
    }

    func testCorruptSavedSessionLeavesSingleBlankTab() async throws {
        let (client, _, _, _) = makeFixtures()
        client.seedSetting(AppSettingKey.savedSession, "{not json")
        let viewModel = ExplorerViewModel(client: client)

        await viewModel.loadProfiles()
        await viewModel.restoreLastSessionIfEnabled()

        XCTAssertEqual(viewModel.contexts.count, 1)
        XCTAssertTrue(client.allBrowseCalls.isEmpty)
    }

    func testProfileLoadFailureDoesNotOverwriteSavedSession() async throws {
        let savedJSON = savedSessionJSON(
            tabs: [SavedSessionTab(profileID: profile.id, databaseName: "tenant_a", tableName: "orders")],
            activeIndex: 0
        )
        let client = SessionRestoreFixtureClient(
            profile: profile,
            databases: [],
            tables: [],
            settings: [AppSettingKey.savedSession: savedJSON],
            profileLoadFails: true
        )
        let viewModel = ExplorerViewModel(client: client)

        await viewModel.loadProfiles()
        await viewModel.restoreLastSessionIfEnabled()

        XCTAssertEqual(client.storedSetting(AppSettingKey.savedSession), savedJSON)
        XCTAssertEqual(viewModel.contexts.count, 1)
        XCTAssertNil(viewModel.selectedProfileID)
    }

    func testQuittingMidRestoreKeepsSavedTablesOnDisk() async throws {
        let gate = RestoreCatalogGate()
        let (client, firstDatabase, firstTable, secondTable) = makeFixtures(tableCatalogGate: gate)
        let savedJSON = savedSessionJSON(
            tabs: [
                SavedSessionTab(profileID: profile.id, databaseName: firstDatabase.name, tableName: firstTable.name),
                SavedSessionTab(profileID: profile.id, databaseName: secondTable.database.name, tableName: secondTable.name),
            ],
            activeIndex: 1
        )
        client.seedSetting(AppSettingKey.savedSession, savedJSON)
        let viewModel = ExplorerViewModel(client: client)

        await viewModel.loadProfiles()
        let restoreTask = Task { @MainActor in
            await viewModel.restoreLastSessionIfEnabled()
        }
        _ = try await Self.waitUntil { () -> Bool? in
            guard viewModel.contexts.count == 2,
                  viewModel.contexts.allSatisfy({ $0.tablesState == .loading })
            else { return nil }
            return true
        }

        // Quit while the table catalogs are still loading. The in-flight
        // snapshot has databases but no tables yet, so it must not replace the
        // saved navigation.
        await viewModel.flushPendingSaves()
        XCTAssertEqual(client.storedSetting(AppSettingKey.savedSession), savedJSON)

        await gate.open()
        await restoreTask.value
        XCTAssertEqual(viewModel.activeContext.selectedTable, secondTable)
    }

    func testScheduleSessionSaveWritesDebouncedSnapshot() async throws {
        let (client, firstDatabase, firstTable, _) = makeFixtures()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()

        viewModel.select(profile: profile)
        viewModel.select(database: firstDatabase)
        viewModel.select(table: firstTable)
        viewModel.scheduleSessionSave()

        let written = try await Self.waitUntil { client.storedSetting(AppSettingKey.savedSession) }
        let decoded = SavedSession.decode(try XCTUnwrap(written))
        XCTAssertEqual(decoded?.tabs.count, 1)
        XCTAssertEqual(decoded?.tabs.first?.profileID, profile.id)
        XCTAssertEqual(decoded?.tabs.first?.databaseName, firstDatabase.name)
        XCTAssertEqual(decoded?.tabs.first?.tableName, firstTable.name)
        XCTAssertEqual(decoded?.activeTabIndex, 0)
    }

    func testClosingFinalTabPersistsItsBlankReplacement() async throws {
        let (client, firstDatabase, firstTable, _) = makeFixtures()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: profile)
        viewModel.select(database: firstDatabase)
        viewModel.select(table: firstTable)

        viewModel.closeActiveTab()

        let written = try await Self.waitUntil { client.storedSetting(AppSettingKey.savedSession) }
        let saved = try XCTUnwrap(SavedSession.decode(written))
        XCTAssertEqual(saved.tabs, [SavedSessionTab(profileID: "", databaseName: nil, tableName: nil)])
    }

    func testReorderingTabsPersistsOrderAndActiveTabIndex() async throws {
        let (client, firstDatabase, firstTable, secondTable) = makeFixtures()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()

        viewModel.select(profile: profile)
        viewModel.select(database: firstDatabase)
        viewModel.select(table: firstTable)
        viewModel.addContext()
        let secondContextID = viewModel.activeContextID
        viewModel.select(profile: profile)
        viewModel.select(database: secondTable.database)
        viewModel.select(table: secondTable)

        let firstContextID = viewModel.contexts.first!.id
        XCTAssertTrue(viewModel.moveContext(sourceID: firstContextID, relativeTo: secondContextID))
        await viewModel.flushPendingSaves()

        let saved = SavedSession.decode(try XCTUnwrap(client.storedSetting(AppSettingKey.savedSession)))
        XCTAssertEqual(saved?.tabs.map(\.tableName), [secondTable.name, firstTable.name])
        XCTAssertEqual(saved?.activeTabIndex, 0)
    }

    func testSavedSessionDecodeNormalizesMalformedSnapshots() throws {
        XCTAssertNil(SavedSession.decode("not json"))
        XCTAssertNil(SavedSession.decode(SavedSession(tabs: [], activeTabIndex: 0).encodedJSON().unsafelyUnwrapped))

        let tabs = (0..<12).map { index in
            SavedSessionTab(profileID: "p\(index)", databaseName: nil, tableName: nil)
        }
        let normalized = SavedSession(tabs: tabs, activeTabIndex: 40)
        XCTAssertEqual(normalized.tabs.count, SavedSession.maximumTabs)
        XCTAssertEqual(normalized.activeTabIndex, SavedSession.maximumTabs - 1)
        XCTAssertEqual(SavedSession(tabs: tabs, activeTabIndex: -3).activeTabIndex, 0)
    }

    private static func waitUntil<Value>(
        timeout: TimeInterval = 5,
        _ value: @escaping () -> Value?
    ) async throws -> Value {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if let current = value() { return current }
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        throw TimeoutError()
    }
}

private struct TimeoutError: Error {}
