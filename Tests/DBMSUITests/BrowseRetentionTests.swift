@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

private final class BrowseGate: @unchecked Sendable {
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

/// Serves one table. The first browse always succeeds; afterwards each
/// refresh can be gated (to observe the in-flight state) or forced to fail
/// (to observe retained-data behavior) without touching other loads.
private final class BrowseRetentionFakeClient: ExplorerClient, @unchecked Sendable {
    let profile = ExplorerProfile(
        id: "profile-retention", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    let database = ExplorerDatabase(profileID: "profile-retention", name: "tenant")
    var table: ExplorerTable { ExplorerTable(database: database, name: "events") }

    private let stateLock = NSLock()
    private var pendingGate: BrowseGate?
    private var failNextBrowseValue = false

    var failNextBrowse: Bool {
        get {
            stateLock.lock()
            defer { stateLock.unlock() }
            return failNextBrowseValue
        }
        set {
            stateLock.lock()
            failNextBrowseValue = newValue
            stateLock.unlock()
        }
    }

    func gateNextBrowse() {
        stateLock.lock()
        pendingGate = BrowseGate()
        stateLock.unlock()
    }

    func releaseGate() {
        stateLock.lock()
        let gate = pendingGate
        pendingGate = nil
        stateLock.unlock()
        gate?.open()
    }

    func takeGateIfAny() -> BrowseGate? {
        stateLock.lock()
        defer { stateLock.unlock() }
        return pendingGate
    }

    private func snapshot(table: ExplorerTable, offset: Int) -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "status", type: "VARCHAR", isNullable: true)
            ],
            rows: [["1", "paid"], ["2", "open"]],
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
        if let gate = takeGateIfAny() {
            let deadline = Date().addingTimeInterval(10)
            while !gate.openNow && !Task.isCancelled && Date() < deadline {
                try await Task.sleep(nanoseconds: 5_000_000)
            }
        }
        if failNextBrowse {
            throw ExplorerClientError.connection(message: "server unreachable")
        }
        return snapshot(table: table, offset: request.offset)
    }
}

@MainActor
final class BrowseRetentionTests: XCTestCase {
    private func makeLoadedViewModel(client: BrowseRetentionFakeClient) async -> ExplorerViewModel {
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        if let table = viewModel.filteredTables.first {
            viewModel.select(table: table)
        }
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertNotNil(viewModel.loadedSnapshot, "expected an initially loaded page")
        return viewModel
    }

    private func waitFor(_ condition: @autoclosure () -> Bool, timeout: TimeInterval = 2) async -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if condition() { return true }
            try? await Task.sleep(for: .milliseconds(10))
        }
        return condition()
    }

    /// A failed refresh of a displayed page must keep that page installed and
    /// raise the banner instead of blanking the workspace.
    func testFailedRefreshRetainsDisplayedPageAndRaisesBanner() async throws {
        let client = BrowseRetentionFakeClient()
        let viewModel = await makeLoadedViewModel(client: client)
        let retainedSnapshot = try XCTUnwrap(viewModel.loadedSnapshot)

        client.failNextBrowse = true
        viewModel.refreshTable()
        // The strip is guaranteed a minimum visible beat, so wait for it to
        // settle instead of asserting on a fixed sleep.
        _ = await waitFor(!viewModel.isTableRefreshInFlight, timeout: 5)

        XCTAssertEqual(viewModel.tableState, .loaded(retainedSnapshot))
        XCTAssertEqual(viewModel.retainedDataError, "server unreachable")
        XCTAssertFalse(viewModel.isTableRefreshInFlight)

        viewModel.dismissRetainedDataError()
        XCTAssertNil(viewModel.retainedDataError)
    }

    /// While a gated refresh runs, the previous page stays displayed (no
    /// `.loading` swap) and `isTableRefreshInFlight` is observable.
    func testInFlightRefreshKeepsPageDisplayedAndSetsFlag() async throws {
        let client = BrowseRetentionFakeClient()
        let viewModel = await makeLoadedViewModel(client: client)
        let retainedSnapshot = try XCTUnwrap(viewModel.loadedSnapshot)

        client.gateNextBrowse()
        viewModel.refreshTable()

        let flagRaised = await waitFor(viewModel.isTableRefreshInFlight)
        XCTAssertTrue(flagRaised)
        XCTAssertEqual(viewModel.tableState, .loaded(retainedSnapshot), "displayed page must not be replaced by a loading state")

        client.releaseGate()
        _ = await waitFor(!viewModel.isTableRefreshInFlight)
        try? await Task.sleep(for: .milliseconds(50))

        XCTAssertFalse(viewModel.isTableRefreshInFlight)
        XCTAssertNil(viewModel.retainedDataError)
        guard case .loaded = viewModel.tableState else {
            return XCTFail("expected a loaded state after the refresh completed")
        }
    }

    /// The very first load of a table has nothing to retain, so it keeps the
    /// full-pane failure state and never sets the banner.
    func testFirstLoadFailureUsesFullPaneFailureWithoutBanner() async throws {
        let client = BrowseRetentionFakeClient()
        client.failNextBrowse = true
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        if let table = viewModel.filteredTables.first {
            viewModel.select(table: table)
        }
        try? await Task.sleep(for: .milliseconds(100))

        guard case .failed(let message) = viewModel.tableState else {
            return XCTFail("expected a failed first load, got \(viewModel.tableState)")
        }
        XCTAssertEqual(message, "server unreachable")
        XCTAssertNil(viewModel.retainedDataError)
        XCTAssertFalse(viewModel.isTableRefreshInFlight)
    }
}
