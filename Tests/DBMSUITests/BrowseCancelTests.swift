@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

private final class BrowseCancelGate: @unchecked Sendable {
    private let lock = NSLock()
    private var isOpen = false

    func open() {
        lock.lock()
        isOpen = true
        lock.unlock()
    }

    var openNow: Bool {
        lock.lock()
        defer { lock.unlock() }
        return isOpen
    }
}

/// Gated browse client: each browse blocks until its gate opens, so tests can
/// observe the in-flight state and cancel deterministically.
private final class BrowseCancelFakeClient: ExplorerClient, @unchecked Sendable {
    let profile = ExplorerProfile(
        id: "profile-cancel", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let database = ExplorerDatabase(profileID: "profile-cancel", name: "tenant")
    var table: ExplorerTable { ExplorerTable(database: database, name: "events") }

    private let stateLock = NSLock()
    private var pendingGate: BrowseCancelGate?
    private var autoGateNext = false

    func gateNextBrowse() -> BrowseCancelGate {
        let gate = BrowseCancelGate()
        stateLock.lock()
        pendingGate = gate
        stateLock.unlock()
        return gate
    }

    func autoGateFollowingBrowses() {
        stateLock.lock()
        autoGateNext = true
        stateLock.unlock()
    }

    private func takeGate() -> BrowseCancelGate? {
        stateLock.lock()
        defer { stateLock.unlock() }
        if let gate = pendingGate {
            pendingGate = autoGateNext ? BrowseCancelGate() : nil
            // When auto-gating, keep a fresh gate for the next browse while
            // handing out the current one.
            if autoGateNext, pendingGate == nil {
                pendingGate = BrowseCancelGate()
            }
            return gate
        }
        if autoGateNext {
            let gate = BrowseCancelGate()
            pendingGate = BrowseCancelGate()
            return gate
        }
        return nil
    }

    func releaseGate() {
        stateLock.lock()
        let gate = pendingGate
        pendingGate = nil
        stateLock.unlock()
        gate?.open()
    }

    private func snapshot(table: ExplorerTable, offset: Int) -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")
            ],
            rows: [["1"]],
            offset: offset,
            hasMore: false
        )
    }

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
        if let gate = takeGate() {
            let deadline = Date().addingTimeInterval(10)
            while !gate.openNow && !Task.isCancelled && Date() < deadline {
                try? await Task.sleep(nanoseconds: 5_000_000)
            }
            // A cancelled wait must not produce a page; the view model drops
            // it via Task.isCancelled, but throwing here models a client that
            // also stops promptly.
            if Task.isCancelled { throw CancellationError() }
        }
        return snapshot(table: table, offset: request.offset)
    }
}

@MainActor
final class BrowseCancelTests: XCTestCase {
    private func waitFor(_ condition: @autoclosure () -> Bool, timeout: TimeInterval = 5) async -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if condition() { return true }
            try? await Task.sleep(for: .milliseconds(10))
        }
        return condition()
    }

    private func makeLoadedViewModel(client: BrowseCancelFakeClient) async -> ExplorerViewModel {
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        if let table = viewModel.filteredTables.first {
            viewModel.select(table: table)
        }
        let loaded = await waitFor(viewModel.loadedSnapshot != nil)
        XCTAssertTrue(loaded, "expected an initially loaded page")
        return viewModel
    }

    func testCancelInitialLoadLandsOnRetryableCancelledState() async throws {
        let client = BrowseCancelFakeClient()
        let gate = client.gateNextBrowse()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        guard let table = viewModel.filteredTables.first else {
            return XCTFail("expected a table in the catalog")
        }
        viewModel.select(table: table)

        let wentInFlight = await waitFor(viewModel.isTableLoadInFlight)
        XCTAssertTrue(wentInFlight, "expected the initial load to go in flight")
        viewModel.cancelTableLoad()

        XCTAssertFalse(viewModel.isTableRefreshInFlight)
        XCTAssertFalse(viewModel.isTableLoadInFlight)
        guard case let .failed(message) = viewModel.tableState else {
            return XCTFail("expected a failed cancelled state, got \(viewModel.tableState)")
        }
        XCTAssertTrue(message.lowercased().contains("cancel"), message)

        // The gated response arrives late and must not overwrite the cancel.
        gate.open()
        try? await Task.sleep(for: .milliseconds(100))
        guard case let .failed(lateMessage) = viewModel.tableState else {
            return XCTFail("late response overwrote the cancelled state: \(viewModel.tableState)")
        }
        XCTAssertTrue(lateMessage.lowercased().contains("cancel"), lateMessage)

        // Retry reissues the request and loads.
        viewModel.retryCurrentLoad()
        let retried = await waitFor(viewModel.loadedSnapshot != nil)
        XCTAssertTrue(retried, "expected retry to load")
    }

    func testCancelRefreshKeepsDisplayedPageAndClearsStrip() async throws {
        let client = BrowseCancelFakeClient()
        let viewModel = await makeLoadedViewModel(client: client)
        let retained = try XCTUnwrap(viewModel.loadedSnapshot)
        _ = client.gateNextBrowse()

        viewModel.refreshTable()
        let stripRaised = await waitFor(viewModel.isTableRefreshInFlight)
        XCTAssertTrue(stripRaised, "expected the refresh strip to raise")

        viewModel.cancelTableLoad()

        XCTAssertFalse(viewModel.isTableRefreshInFlight)
        XCTAssertFalse(viewModel.isTableLoadInFlight)
        XCTAssertEqual(viewModel.tableState, .loaded(retained))
        XCTAssertNil(viewModel.retainedDataError)

        client.releaseGate()
        try? await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(viewModel.tableState, .loaded(retained), "late refresh must not replace the retained page")
        XCTAssertNil(viewModel.retainedDataError)
        XCTAssertFalse(viewModel.isTableRefreshInFlight)
    }

    func testCancelOverviewReturnsToIdle() async throws {
        let client = BrowseCancelFakeClient()
        let viewModel = await makeLoadedViewModel(client: client)
        guard let table = viewModel.selectedTable else {
            return XCTFail("expected a selected table")
        }
        _ = table
        viewModel.loadTableOverview()
        // Overview uses the same fake browse path indirectly; at minimum the
        // cancel call must be safe when nothing is in flight.
        viewModel.cancelTableOverview()
        if case .loading = viewModel.tableOverviewState {
            XCTFail("expected overview loading to clear after cancel")
        }
    }
}
