@testable import DBMSUI
import Combine
import DBMSFFI
import Foundation
import XCTest

/// Records whether the engine-side session was probed and how often the full
/// page browse ran, so tests can assert the transfer-skipping fast path.
private final class SessionProbeRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var probes = 0
    private var browses: [(table: String, refresh: Bool)] = []
    /// `nil` emulates "no matching snapshot"; a value is compared against the
    /// generation stamped on snapshots. `mismatched` forces the slow path.
    enum ProbeOutcome { case noMatch, match, mismatched }
    var outcome = ProbeOutcome.match

    func recordProbe() { lock.withLock { probes += 1 } }
    func recordBrowse(tableName: String, refresh: Bool) {
        lock.withLock { browses.append((tableName, refresh)) }
    }

    var probeCount: Int { lock.withLock { probes } }
    var browseCount: Int { lock.withLock { browses.count } }
}

private final class ProbeFakeClient: ExplorerClient {
    static let snapshotGeneration: UInt64 = 7_331

    let profile = ExplorerProfile(
        id: "profile-a", name: "Staging", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let tenant = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
    var users: ExplorerTable { ExplorerTable(database: tenant, name: "users") }
    var auditEvents: ExplorerTable { ExplorerTable(database: tenant, name: "audit_events") }

    let recorder = SessionProbeRecorder()

    func profiles() async throws -> [ExplorerProfile] { [profile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { self.profile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [tenant], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        database == tenant.name ? tenant : nil
    }
    func tables(
        in database: ExplorerDatabase,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerTable> {
        .init(items: [users, auditEvents], hasMore: false)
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
            hasMore: false,
            schemaGeneration: Self.snapshotGeneration
        )
    }

    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        recorder.recordBrowse(tableName: table.name, refresh: refresh)
        return try await browse(table: table, request: request, refresh: refresh)
    }

    func probeTableSession(
        sessionID: String,
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest
    ) async throws -> UInt64? {
        recorder.recordProbe()
        switch recorder.outcome {
        case .noMatch: return nil
        case .match: return Self.snapshotGeneration
        case .mismatched: return Self.snapshotGeneration &+ 1
        }
    }

    func clearTableSession(sessionID: String) async throws {}
}

@MainActor
final class SessionProbeFastPathTests: XCTestCase {
    private func settle() async {
        for _ in 0..<10 { await Task.yield() }
    }

    func testRevisitWithMatchingGenerationSkipsPageTransfer() async {
        let client = ProbeFakeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(database: client.tenant)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        XCTAssertEqual(viewModel.loadedSnapshot?.schemaGeneration, ProbeFakeClient.snapshotGeneration)

        // Leaving re-issues a page load for the other table; capture that as
        // the baseline before returning to users.
        viewModel.select(table: client.auditEvents)
        await settle()
        let browsesBeforeRevisit = client.recorder.browseCount

        viewModel.goToPreviousTable()
        await settle()

        XCTAssertGreaterThan(client.recorder.probeCount, 0, "revisit must consult the session probe")
        XCTAssertEqual(
            client.recorder.browseCount,
            browsesBeforeRevisit,
            "a matching generation must skip the full page browse"
        )
        XCTAssertEqual(viewModel.loadedSnapshot?.table, client.users)
    }

    func testSwitchingBackToAVisitedTabKeepsItsPageVisibleSynchronously() async {
        let client = ProbeFakeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(database: client.tenant)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        let firstTabID = viewModel.activeContextID
        let usersSnapshot = try! XCTUnwrap(viewModel.loadedSnapshot)

        viewModel.openTable(inNewTab: client.auditEvents)
        await settle()
        let secondTabID = viewModel.activeContextID
        XCTAssertNotEqual(secondTabID, firstTabID)

        viewModel.activateContext(firstTabID)

        XCTAssertEqual(
            viewModel.tableState,
            .loaded(usersSnapshot),
            "switching to a visited tab must keep its retained page installed before async work runs"
        )
        XCTAssertFalse(viewModel.isTableRefreshInFlight)
    }

    func testSwitchingBackRestoresRetainedBrowseControlsBeforeProbe() async throws {
        let client = ProbeFakeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(database: client.tenant)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        viewModel.setBrowsePageSize(.fifty)
        viewModel.setSortColumn("id")
        viewModel.setSortDirection(.descending)
        await settle()
        let firstTabID = viewModel.activeContextID
        let retainedSnapshot = try XCTUnwrap(viewModel.loadedSnapshot)
        let retainedRequest = viewModel.activeBrowseRequest

        viewModel.openTable(inNewTab: client.auditEvents)
        await settle()
        viewModel.activateContext(firstTabID)

        XCTAssertEqual(viewModel.tableState, .loaded(retainedSnapshot))
        XCTAssertEqual(viewModel.activeBrowseRequest, retainedRequest)
        XCTAssertEqual(viewModel.browsePageSize, .fifty)
        XCTAssertEqual(viewModel.sortColumn, "id")
        XCTAssertEqual(viewModel.sortDirection, .descending)
    }

    func testStaleRetainedTabPageRefreshesInPlaceWithoutLoadingTransition() async throws {
        let client = ProbeFakeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(database: client.tenant)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        let firstTabID = viewModel.activeContextID
        let retainedSnapshot = try XCTUnwrap(viewModel.loadedSnapshot)

        viewModel.openTable(inNewTab: client.auditEvents)
        await settle()

        var stateEvents: [ExplorerLoadState<ExplorerTableSnapshot>] = []
        var cancellables = Set<AnyCancellable>()
        viewModel.$tableState.sink { stateEvents.append($0) }.store(in: &cancellables)
        let eventCountBeforeSwitch = stateEvents.count
        let browseCountBeforeSwitch = client.recorder.browseCount
        client.recorder.outcome = .mismatched

        viewModel.activateContext(firstTabID)

        XCTAssertEqual(viewModel.tableState, .loaded(retainedSnapshot))
        await settle()

        XCTAssertGreaterThan(client.recorder.browseCount, browseCountBeforeSwitch)
        XCTAssertEqual(viewModel.loadedSnapshot?.table, client.users)
        let switchEvents = stateEvents.dropFirst(eventCountBeforeSwitch)
        XCTAssertFalse(
            switchEvents.contains { state in
                switch state {
                case .idle, .loading: return true
                case .loaded, .empty, .failed: return false
                }
            },
            "a stale cached page should refresh in place instead of publishing a full-pane loading state"
        )
    }

    func testSwitchingToBlankTabDoesNotKeepThePreviousTabPage() async throws {
        let client = ProbeFakeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(database: client.tenant)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        let populatedTabID = viewModel.activeContextID
        XCTAssertNotNil(viewModel.loadedSnapshot)

        viewModel.addContext()
        let blankTabID = viewModel.activeContextID
        viewModel.activateContext(populatedTabID)
        XCTAssertEqual(viewModel.loadedSnapshot?.table, client.users)

        viewModel.activateContext(blankTabID)

        XCTAssertNil(viewModel.selectedTable)
        XCTAssertEqual(viewModel.tableState, .idle)
    }

    func testProbeWithoutMatchFallsBackToBrowse() async {
        let client = ProbeFakeClient()
        client.recorder.outcome = .noMatch
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(database: client.tenant)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        viewModel.select(table: client.auditEvents)
        await settle()
        let browsesBeforeRevisit = client.recorder.browseCount

        viewModel.goToPreviousTable()
        await settle()

        XCTAssertGreaterThan(client.recorder.browseCount, browsesBeforeRevisit, "no cached page must fall through to browse")
        XCTAssertEqual(viewModel.loadedSnapshot?.table, client.users)
    }

    func testMismatchedGenerationRefetches() async {
        let client = ProbeFakeClient()
        client.recorder.outcome = .mismatched
        let viewModel = ExplorerViewModel(client: client)

        viewModel.select(database: client.tenant)
        await settle()
        viewModel.select(table: client.users)
        await settle()
        let browsesAfterFirstLoad = client.recorder.browseCount

        viewModel.select(table: client.auditEvents)
        await settle()
        viewModel.goToPreviousTable()
        await settle()

        XCTAssertGreaterThan(client.recorder.browseCount, browsesAfterFirstLoad, "generation mismatch must refetch")
        XCTAssertEqual(viewModel.loadedSnapshot?.table, client.users)
    }
}
