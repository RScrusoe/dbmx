@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// A minimal `ExplorerClient` fake: it implements only the handful of
/// protocol methods without a default no-op/throwing implementation, plus
/// the connect/query timeout accessors under test. Everything else falls
/// back to the protocol's own defaults (see `ExplorerClient.swift`).
private final class TimeoutPreferenceFakeClient: ExplorerClient, @unchecked Sendable {
    private let lock = NSLock()
    private var connectTimeoutSeconds: Int?
    private var queryTimeoutSeconds: Int?
    private(set) var connectTimeoutWrites: [Int] = []
    private(set) var queryTimeoutWrites: [Int] = []
    var failReads = false
    var failWrites = false

    init(connectTimeoutSeconds: Int? = nil, queryTimeoutSeconds: Int? = nil) {
        self.connectTimeoutSeconds = connectTimeoutSeconds
        self.queryTimeoutSeconds = queryTimeoutSeconds
    }

    func profiles() async throws -> [ExplorerProfile] { [] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile {
        throw ExplorerClientError.bindingsUnavailable
    }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? { nil }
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
        throw ExplorerClientError.bindingsUnavailable
    }

    func readConnectTimeoutSeconds() async throws -> Int? {
        if failReads { throw ExplorerClientError.operation(message: "read failed") }
        return lock.withLock { connectTimeoutSeconds }
    }

    func writeConnectTimeoutSeconds(_ seconds: Int) async throws {
        if failWrites { throw ExplorerClientError.validation(message: "out of range") }
        lock.withLock {
            connectTimeoutSeconds = seconds
            connectTimeoutWrites.append(seconds)
        }
    }

    func readQueryTimeoutSeconds() async throws -> Int? {
        if failReads { throw ExplorerClientError.operation(message: "read failed") }
        return lock.withLock { queryTimeoutSeconds }
    }

    func writeQueryTimeoutSeconds(_ seconds: Int) async throws {
        if failWrites { throw ExplorerClientError.validation(message: "out of range") }
        lock.withLock {
            queryTimeoutSeconds = seconds
            queryTimeoutWrites.append(seconds)
        }
    }
}

@MainActor
final class ConnectionTimeoutPreferenceTests: XCTestCase {
    private func settle() async {
        for _ in 0..<10 { await Task.yield() }
    }

    func testDefaultsMatchThePreviouslyHardcodedConnectorValues() {
        let client = TimeoutPreferenceFakeClient()
        let viewModel = ExplorerViewModel(client: client)

        XCTAssertEqual(viewModel.connectTimeoutSeconds, 10)
        XCTAssertEqual(viewModel.queryTimeoutSeconds, 60)
    }

    func testLoadConnectionTimeoutPreferencesAppliesStoredValues() async {
        let client = TimeoutPreferenceFakeClient(connectTimeoutSeconds: 25, queryTimeoutSeconds: 120)
        let viewModel = ExplorerViewModel(client: client)

        await viewModel.loadConnectionTimeoutPreferences()

        XCTAssertEqual(viewModel.connectTimeoutSeconds, 25)
        XCTAssertEqual(viewModel.queryTimeoutSeconds, 120)
    }

    func testLoadConnectionTimeoutPreferencesKeepsDefaultsWhenUnset() async {
        let client = TimeoutPreferenceFakeClient()
        let viewModel = ExplorerViewModel(client: client)

        await viewModel.loadConnectionTimeoutPreferences()

        XCTAssertEqual(viewModel.connectTimeoutSeconds, 10)
        XCTAssertEqual(viewModel.queryTimeoutSeconds, 60)
    }

    func testLoadConnectionTimeoutPreferencesKeepsDefaultsWhenReadFails() async {
        let client = TimeoutPreferenceFakeClient()
        client.failReads = true
        let viewModel = ExplorerViewModel(client: client)

        await viewModel.loadConnectionTimeoutPreferences()

        XCTAssertEqual(viewModel.connectTimeoutSeconds, 10)
        XCTAssertEqual(viewModel.queryTimeoutSeconds, 60)
    }

    func testSetConnectTimeoutSecondsClampsToTheValidRange() async {
        let client = TimeoutPreferenceFakeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.setConnectTimeoutSeconds(0)
        XCTAssertEqual(viewModel.connectTimeoutSeconds, 1)

        viewModel.setConnectTimeoutSeconds(1000)
        XCTAssertEqual(viewModel.connectTimeoutSeconds, 600)

        viewModel.setConnectTimeoutSeconds(45)
        XCTAssertEqual(viewModel.connectTimeoutSeconds, 45)

        await viewModel.flushPendingSaves()
        XCTAssertEqual(client.connectTimeoutWrites.last, 45)
    }

    func testSetQueryTimeoutSecondsClampsToTheValidRange() async {
        let client = TimeoutPreferenceFakeClient()
        let viewModel = ExplorerViewModel(client: client)

        viewModel.setQueryTimeoutSeconds(0)
        XCTAssertEqual(viewModel.queryTimeoutSeconds, 1)

        viewModel.setQueryTimeoutSeconds(1000)
        XCTAssertEqual(viewModel.queryTimeoutSeconds, 600)

        viewModel.setQueryTimeoutSeconds(90)
        XCTAssertEqual(viewModel.queryTimeoutSeconds, 90)

        await viewModel.flushPendingSaves()
        XCTAssertEqual(client.queryTimeoutWrites.last, 90)
    }

    func testConnectionTimeoutRangeSecondsIsOneToSixHundred() {
        XCTAssertEqual(ExplorerViewModel.connectionTimeoutRangeSeconds, 1...600)
    }
}
