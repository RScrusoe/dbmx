@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// Gate that lets a test observe the exact moment a catalog call is in flight,
/// then release it. Mirrors the CommandPaletteCatalogGate idiom.
private actor CoalescingGate {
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

/// Counting fake whose catalog calls can be held in flight behind a gate. The
/// count is bumped before the gate wait, so a duplicate that is NOT coalesced
/// is observable even while gated.
private final class InFlightCoalescingFakeClient: ExplorerClient, @unchecked Sendable {
    let profileA = ExplorerProfile(
        id: "coalesce-a", name: "A", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let profileB = ExplorerProfile(
        id: "coalesce-b", name: "B", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    var dbA: ExplorerDatabase { ExplorerDatabase(profileID: profileA.id, name: "tenant_a") }
    var dbB: ExplorerDatabase { ExplorerDatabase(profileID: profileA.id, name: "tenant_b") }
    var tablesOfA: [ExplorerTable] {
        [ExplorerTable(database: dbA, name: "users"), ExplorerTable(database: dbA, name: "events")]
    }
    var tablesOfB: [ExplorerTable] { [ExplorerTable(database: dbB, name: "audit")] }

    private let lock = NSLock()
    private var searchCalls: [(profileID: String, query: String, refresh: Bool)] = []
    private var tableCalls: [(databaseID: String, refresh: Bool)] = []
    private var overviewCallTables: [String] = []
    private var searchGate: CoalescingGate?
    private var tablesGate: CoalescingGate?
    private var overviewGate: CoalescingGate?

    var searchCount: Int { lock.withLock { searchCalls.count } }
    var searchRefreshes: [Bool] { lock.withLock { searchCalls.map(\.refresh) } }
    var lastSearchKey: (profileID: String, query: String)? {
        lock.withLock { searchCalls.last.map { ($0.profileID, $0.query) } }
    }
    var tableCount: Int { lock.withLock { tableCalls.count } }
    var tableRefreshes: [Bool] { lock.withLock { tableCalls.map(\.refresh) } }
    var overviewCount: Int { lock.withLock { overviewCallTables.count } }
    var overviewTables: [String] { lock.withLock { overviewCallTables } }

    func gateSearch() -> CoalescingGate {
        let gate = CoalescingGate()
        lock.withLock { searchGate = gate }
        return gate
    }

    func gateTables() -> CoalescingGate {
        let gate = CoalescingGate()
        lock.withLock { tablesGate = gate }
        return gate
    }

    func gateOverview() -> CoalescingGate {
        let gate = CoalescingGate()
        lock.withLock { overviewGate = gate }
        return gate
    }

    func profiles() async throws -> [ExplorerProfile] { [profileA, profileB] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { profileA }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { nil }

    func searchDatabases(profileID: String, query: String, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        lock.withLock { searchCalls.append((profileID, query, refresh)) }
        let gate = lock.withLock { searchGate }
        await gate?.markEntered()
        await gate?.waitUntilOpen()
        let databases = profileID == profileA.id ? [dbA, dbB] : []
        return .init(items: databases.filter { query.isEmpty || $0.name.contains(query) }, hasMore: false)
    }

    func tables(in database: ExplorerDatabase, refresh: Bool) async throws -> ExplorerCatalogResult<ExplorerTable> {
        lock.withLock { tableCalls.append((database.id, refresh)) }
        let gate = lock.withLock { tablesGate }
        await gate?.markEntered()
        await gate?.waitUntilOpen()
        return .init(items: database == dbA ? tablesOfA : tablesOfB, hasMore: false)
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

    func overview(table: ExplorerTable) async throws -> ExplorerTableOverview {
        lock.withLock { overviewCallTables.append(table.id) }
        let gate = lock.withLock { overviewGate }
        await gate?.markEntered()
        await gate?.waitUntilOpen()
        return ExplorerTableOverview(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")],
            indexes: [],
            stats: ExplorerTableStats()
        )
    }
}

@MainActor
private func coalescingSettle() async {
    for _ in 0..<20 { await Task.yield() }
}

@MainActor
private func waitForCoalescing(_ condition: @MainActor () -> Bool, timeout: TimeInterval = 5) async -> Bool {
    let deadline = Date().addingTimeInterval(timeout)
    while Date() < deadline {
        if condition() { return true }
        try? await Task.sleep(for: .milliseconds(10))
    }
    return condition()
}

@MainActor
private func requireCoalescing(
    _ condition: @MainActor () -> Bool,
    timeout: TimeInterval = 5,
    file: StaticString = #filePath,
    line: UInt = #line
) async {
    let reached = await waitForCoalescing(condition, timeout: timeout)
    XCTAssertTrue(reached, file: file, line: line)
}

@MainActor
final class InFlightDatabaseSearchCoalescingTests: XCTestCase {
    func testDuplicateSearchInSameTurnFetchesOnce() async {
        let client = InFlightCoalescingFakeClient()
        let context = ExplorerContextViewModel(client: client)
        context.select(profile: client.profileA, loadDatabaseCatalog: false)
        context.databaseSearchText = "tenant"

        let gate = client.gateSearch()
        context.startDatabaseSearch(refresh: false, debounce: false)
        context.startDatabaseSearch(refresh: false, debounce: false)
        await gate.waitUntilEntered()
        XCTAssertEqual(context.databasesState, .loading)
        await coalescingSettle()
        XCTAssertEqual(client.searchCount, 1, "same profile+query in the same turn must join the in-flight load")

        await gate.open()
        await requireCoalescing({ context.databasesState == .loaded([client.dbA, client.dbB]) })
        XCTAssertEqual(client.searchCount, 1)
    }

    func testRefreshDifferentQueryAndDifferentProfileEachForceANewFetch() async {
        let client = InFlightCoalescingFakeClient()
        let context = ExplorerContextViewModel(client: client)
        context.select(profile: client.profileA, loadDatabaseCatalog: false)
        context.databaseSearchText = "tenant"

        // Complete one baseline fetch so the marker-clearing path is exercised.
        context.startDatabaseSearch(refresh: false, debounce: false)
        await requireCoalescing({ context.databasesState == .loaded([client.dbA, client.dbB]) })
        XCTAssertEqual(client.searchCount, 1)

        // A fresh unforced call after completion starts a new fetch: the
        // in-flight marker is cleared in the task's defer.
        context.startDatabaseSearch(refresh: false, debounce: false)
        await requireCoalescing({ client.searchCount == 2 })

        // A refresh during an in-flight load forces a second fetch that
        // observes refresh: true.
        let gate = client.gateSearch()
        context.startDatabaseSearch(refresh: false, debounce: false)
        await gate.waitUntilEntered()
        let inFlightCount = client.searchCount
        context.startDatabaseSearch(refresh: true, debounce: false)
        await requireCoalescing({ client.searchCount == inFlightCount + 1 })
        XCTAssertEqual(client.searchRefreshes.last, true)
        await gate.open()
        await requireCoalescing({ context.databasesState == .loaded([client.dbA, client.dbB]) })

        // A different query is a different key and starts a new fetch.
        context.databaseSearchText = "tenant_a"
        context.startDatabaseSearch(refresh: false, debounce: false)
        await requireCoalescing({ client.searchCount == inFlightCount + 2 })
        await requireCoalescing({ context.databasesState == .loaded([client.dbA]) })

        // A different profile is a different key and starts a new fetch.
        context.select(profile: client.profileB, loadDatabaseCatalog: false)
        context.startDatabaseSearch(refresh: false, debounce: false)
        await requireCoalescing({ client.searchCount == inFlightCount + 3 })
        XCTAssertEqual(client.lastSearchKey?.profileID, client.profileB.id)
        await requireCoalescing({ context.databasesState == .empty })
    }
}

@MainActor
final class InFlightTableListCoalescingTests: XCTestCase {
    func testDuplicateTableLoadInSameTurnFetchesOnce() async {
        let client = InFlightCoalescingFakeClient()
        let context = ExplorerContextViewModel(client: client)
        context.select(profile: client.profileA, loadDatabaseCatalog: false)

        let gate = client.gateTables()
        context.select(database: client.dbA)
        await gate.waitUntilEntered()
        context.loadTables(in: client.dbA, refresh: false)
        await coalescingSettle()
        XCTAssertEqual(client.tableCount, 1, "same database in the same turn must join the in-flight load")

        await gate.open()
        await requireCoalescing({ context.tablesState == .loaded(client.tablesOfA) })
        XCTAssertEqual(client.tableCount, 1)

        // Marker cleared on completion: a fresh unforced call refetches, as
        // does the context retry path which delegates to an unforced load.
        context.loadTables(in: client.dbA, refresh: false)
        await requireCoalescing({ client.tableCount == 2 })
        context.retryCurrentLoad()
        await requireCoalescing({ client.tableCount == 3 })
    }

    func testRefreshAndDifferentDatabaseForceNewFetches() async {
        let client = InFlightCoalescingFakeClient()
        let context = ExplorerContextViewModel(client: client)
        context.select(profile: client.profileA, loadDatabaseCatalog: false)

        let gate = client.gateTables()
        context.select(database: client.dbA)
        await gate.waitUntilEntered()
        context.loadTables(in: client.dbA, refresh: true)
        await requireCoalescing({ client.tableCount == 2 })
        XCTAssertEqual(client.tableRefreshes, [false, true], "the forced call must reach the client as refresh: true")
        await gate.open()
        await requireCoalescing({ context.tablesState == .loaded(client.tablesOfA) })

        context.select(database: client.dbB)
        await requireCoalescing({ client.tableCount == 3 })
        await requireCoalescing({ context.tablesState == .loaded(client.tablesOfB) })
    }
}

@MainActor
final class InFlightOverviewCoalescingTests: XCTestCase {
    private func makeLoadedViewModel(_ client: InFlightCoalescingFakeClient) async -> ExplorerViewModel {
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profileA)
        viewModel.select(database: client.dbA)
        await coalescingSettle()
        viewModel.select(table: client.tablesOfA[0])
        await coalescingSettle()
        XCTAssertNotNil(viewModel.loadedSnapshot)
        return viewModel
    }

    func testDuplicateUnforcedOverviewInSameTurnFetchesOnce() async {
        let client = InFlightCoalescingFakeClient()
        let viewModel = await makeLoadedViewModel(client)

        let gate = client.gateOverview()
        viewModel.loadTableOverview(force: false)
        viewModel.loadTableOverview(force: false)
        await gate.waitUntilEntered()
        await coalescingSettle()
        XCTAssertEqual(client.overviewCount, 1, "same table in the same turn must join the in-flight overview")

        await gate.open()
        await requireCoalescing({
            if case .loaded = viewModel.tableOverviewState { return true }
            return false
        })
        XCTAssertEqual(client.overviewCount, 1)

        // Marker cleared on completion: a fresh unforced call refetches.
        viewModel.loadTableOverview(force: false)
        await requireCoalescing({ client.overviewCount == 2 })
    }

    func testForcedOverviewDuringFlightStartsANewFetch() async {
        let client = InFlightCoalescingFakeClient()
        let viewModel = await makeLoadedViewModel(client)

        // The default (force: true) entry used by the refresh and retry
        // buttons must never be coalesced away.
        let gate = client.gateOverview()
        viewModel.loadTableOverview(force: false)
        await gate.waitUntilEntered()
        viewModel.loadTableOverview()
        await requireCoalescing({ client.overviewCount == 2 })
        await gate.open()
        await requireCoalescing({
            if case .loaded = viewModel.tableOverviewState { return true }
            return false
        })
    }

    func testDifferentTableDuringFlightStartsANewFetch() async {
        let client = InFlightCoalescingFakeClient()
        let viewModel = await makeLoadedViewModel(client)
        let first = client.tablesOfA[0]
        let second = client.tablesOfA[1]

        let gate = client.gateOverview()
        viewModel.loadTableOverview(force: false)
        await gate.waitUntilEntered()
        XCTAssertEqual(client.overviewTables, [first.id])

        viewModel.select(table: second)
        await coalescingSettle()
        viewModel.loadTableOverview(force: false)
        await requireCoalescing({ client.overviewCount == 2 })
        XCTAssertEqual(client.overviewTables, [first.id, second.id])

        await gate.open()
        await requireCoalescing({
            guard case let .loaded(overview) = viewModel.tableOverviewState else { return false }
            return overview.table == second
        })
    }
}
