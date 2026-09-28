@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// F-075: slow loads never overwrite the saved preference, and every escape
/// hatch loads unfiltered without persisting.
private final class EscapeRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var requests: [ExplorerTableBrowseRequest] = []
    private var saves: [ExplorerTableBrowsePreference] = []
    private var gateOpen = true
    var shouldFail = false

    func appendRequest(_ value: ExplorerTableBrowseRequest) { lock.withLock { requests.append(value) } }
    func appendSave(_ value: ExplorerTableBrowsePreference) { lock.withLock { saves.append(value) } }
    var allRequests: [ExplorerTableBrowseRequest] { lock.withLock { requests } }
    var allSaves: [ExplorerTableBrowsePreference] { lock.withLock { saves } }
    func closeGate() { lock.withLock { gateOpen = false } }
    func openGate() { lock.withLock { gateOpen = true } }
    var isGateOpen: Bool { lock.withLock { gateOpen } }
    func setShouldFail(_ value: Bool) { lock.withLock { shouldFail = value } }
    var failsNow: Bool { lock.withLock { shouldFail } }
}

private struct EscapeFakeClient: ExplorerClient {
    let savedProfile: ExplorerProfile
    let database: ExplorerDatabase
    let table: ExplorerTable
    let storedPreference: ExplorerTableBrowsePreference?
    let recorder: EscapeRecorder

    init(storedPreference: ExplorerTableBrowsePreference? = nil) {
        let profile = ExplorerProfile(
            id: "profile-a", name: "Staging", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required
        )
        let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
        self.savedProfile = profile
        self.database = database
        self.table = ExplorerTable(database: database, name: "users")
        self.storedPreference = storedPreference
        self.recorder = EscapeRecorder()
    }

    func profiles() async throws -> [ExplorerProfile] { [savedProfile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { savedProfile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { self.database }
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [database], hasMore: false)
    }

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
        while !recorder.isGateOpen && !Task.isCancelled {
            try? await Task.sleep(nanoseconds: 5_000_000)
        }
        if Task.isCancelled { throw CancellationError() }
        if recorder.failsNow {
            throw ExplorerClientError.validation(message: "boom")
        }
        recorder.appendRequest(request)
        return ExplorerTableSnapshot(
            table: table,
            columns: [
                ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
                ExplorerColumn(name: "email", type: "VARCHAR(255)", isNullable: false)
            ],
            rows: [["1", "a@example.test"]],
            offset: request.offset,
            hasMore: false
        )
    }

    func readTableBrowsePreference(
        profileID: String,
        database: String,
        table: String
    ) async throws -> ExplorerTableBrowsePreference? {
        storedPreference
    }

    func saveTableBrowsePreference(
        profileID: String,
        database: String,
        table: String,
        preference: ExplorerTableBrowsePreference
    ) async throws {
        recorder.appendSave(preference)
    }
}

@MainActor
final class SlowFilterEscapeTests: XCTestCase {
    private func makeViewModel(client: EscapeFakeClient) -> ExplorerViewModel {
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        return viewModel
    }

    private func settle(times: Int = 20) async {
        for _ in 0..<times { await Task.yield() }
    }

    private func waitForRequests(_ count: Int, on client: EscapeFakeClient) async {
        for _ in 0..<500 where client.recorder.allRequests.count < count {
            await Task.yield()
        }
        await Task.yield()
    }

    /// Applies email-contains-example through the normal Apply path and waits
    /// for the save.
    private func applyEmailFilter(_ viewModel: ExplorerViewModel, on client: EscapeFakeClient) async {
        viewModel.setFilterColumn("email")
        viewModel.setFilterOperator(.contains)
        viewModel.setFilterValue("example")
        viewModel.applyFilters()
        await waitForRequests(2, on: client)
        for _ in 0..<500 where client.recorder.allSaves.isEmpty {
            await Task.yield()
        }
        await settle()
    }

    func testFastApplyPersists() async {
        let client = EscapeFakeClient()
        let viewModel = makeViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        await applyEmailFilter(viewModel, on: client)
        XCTAssertEqual(client.recorder.allSaves.count, 1)
        XCTAssertEqual(client.recorder.allSaves.first?.filters.count, 1)
        XCTAssertEqual(client.recorder.allSaves.first?.filters.first?.column, "email")
    }

    func testSlowApplySkipsSave() async {
        let client = EscapeFakeClient()
        let viewModel = makeViewModel(client: client)
        // Any real elapsed time exceeds a negative threshold.
        viewModel.durablePreferenceSaveThreshold = -1
        viewModel.select(table: client.table)
        await settle()
        viewModel.setFilterColumn("email")
        viewModel.setFilterOperator(.contains)
        viewModel.setFilterValue("example")
        viewModel.applyFilters()
        await waitForRequests(2, on: client)
        await settle(times: 60)
        // The filtered page still installs for the session; nothing persists.
        XCTAssertEqual(client.recorder.allRequests.last?.filters.count, 1)
        XCTAssertTrue(client.recorder.allSaves.isEmpty)
    }

    func testCancelledApplyNeverSaves() async {
        let client = EscapeFakeClient()
        let viewModel = makeViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        client.recorder.closeGate()
        viewModel.setFilterColumn("email")
        viewModel.setFilterOperator(.contains)
        viewModel.setFilterValue("example")
        viewModel.applyFilters()
        await settle()
        viewModel.cancelTableLoad()
        client.recorder.openGate()
        await settle(times: 60)
        XCTAssertTrue(client.recorder.allSaves.isEmpty)
    }

    func testFailedApplyKeepsPriorSave() async {
        let client = EscapeFakeClient()
        let viewModel = makeViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        await applyEmailFilter(viewModel, on: client)
        XCTAssertEqual(client.recorder.allSaves.count, 1)
        client.recorder.setShouldFail(true)
        viewModel.applyFilters()
        await settle(times: 60)
        // The failed re-apply installs nothing and writes nothing.
        XCTAssertEqual(client.recorder.allSaves.count, 1)
    }

    func testDuplicateCopiesFilteredRequest() async {
        let client = EscapeFakeClient()
        let viewModel = makeViewModel(client: client)
        viewModel.select(table: client.table)
        await settle()
        await applyEmailFilter(viewModel, on: client)
        viewModel.duplicateActiveContext()
        await waitForRequests(3, on: client)
        await settle()
        let duplicated = client.recorder.allRequests.last
        XCTAssertEqual(duplicated?.filters.count, 1)
        XCTAssertEqual(duplicated?.filters.first?.column, "email")
        // The duplicate keeps its own working session state.
        XCTAssertEqual(viewModel.contexts.count, 2)
    }

    func testOpenWithoutSavedFiltersIgnoresPreference() async {
        let stored = ExplorerTableBrowsePreference(
            filters: [ExplorerTableFilter(column: "email", operator: .contains, value: "x")],
            sort: nil
        )
        let client = EscapeFakeClient(storedPreference: stored)
        let viewModel = makeViewModel(client: client)
        viewModel.openTableWithoutSavedFilters(client.table)
        await waitForRequests(1, on: client)
        await settle()
        XCTAssertTrue(client.recorder.allRequests.first?.filters.isEmpty ?? false)
        XCTAssertTrue(client.recorder.allSaves.isEmpty)
    }

    func testEscapeLoadsUnfilteredWithoutPersisting() async {
        let stored = ExplorerTableBrowsePreference(
            filters: [ExplorerTableFilter(column: "email", operator: .contains, value: "x")],
            sort: nil
        )
        let client = EscapeFakeClient(storedPreference: stored)
        let viewModel = makeViewModel(client: client)
        client.recorder.closeGate()
        viewModel.select(table: client.table)
        await settle()
        XCTAssertTrue(viewModel.canRetryWithoutFilters)
        viewModel.cancelAndLoadWithoutFilters()
        client.recorder.openGate()
        await waitForRequests(1, on: client)
        await settle()
        XCTAssertTrue(client.recorder.allRequests.last?.filters.isEmpty ?? false)
        XCTAssertTrue(client.recorder.allSaves.isEmpty)
    }

    func testForgetSavedFiltersWritesEmpty() async {
        let stored = ExplorerTableBrowsePreference(
            filters: [ExplorerTableFilter(column: "email", operator: .contains, value: "x")],
            sort: nil
        )
        let client = EscapeFakeClient(storedPreference: stored)
        let viewModel = makeViewModel(client: client)
        viewModel.forgetSavedFilters(client.table)
        for _ in 0..<500 where client.recorder.allSaves.isEmpty {
            await Task.yield()
        }
        XCTAssertTrue(client.recorder.allSaves.first?.filters.isEmpty ?? false)
        XCTAssertNil(client.recorder.allSaves.first?.sort)
    }
}
