@testable import DBMSUI
import Combine
import DBMSFFI
import Foundation
import XCTest

/// Fake whose session browse returns the SAME stored snapshot per offset, so a
/// reload of an already-displayed page is a no-op by construction, and whose
/// probe always confirms the retained generation.
private final class NoRepublishFakeClient: ExplorerClient, @unchecked Sendable {
    static let generation: UInt64 = 4_242

    let profile = ExplorerProfile(
        id: "norepublish", name: "Prod", host: "db.example.test", port: 3306,
        username: "reader", accessMode: .readOnly, tlsMode: .required
    )
    var database: ExplorerDatabase { ExplorerDatabase(profileID: profile.id, name: "tenant") }
    var table: ExplorerTable { ExplorerTable(database: database, name: "events") }

    private let lock = NSLock()
    private var snapshotsByOffset: [Int: ExplorerTableSnapshot] = [:]
    private var sessionBrowseCountValue = 0
    private var probeCountValue = 0

    var sessionBrowseCount: Int { lock.withLock { sessionBrowseCountValue } }
    var probeCount: Int { lock.withLock { probeCountValue } }

    func snapshot(offset: Int) -> ExplorerTableSnapshot? {
        lock.withLock { snapshotsByOffset[offset] }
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
        snapshotFor(table: table, request: request)
    }
    func browse(
        table: ExplorerTable,
        request: ExplorerTableBrowseRequest,
        sessionID: String,
        refresh: Bool
    ) async throws -> ExplorerTableSnapshot {
        lock.withLock { sessionBrowseCountValue += 1 }
        return snapshotFor(table: table, request: request)
    }
    func probeTableSession(sessionID: String, table: ExplorerTable, request: ExplorerTableBrowseRequest) async throws -> UInt64? {
        lock.withLock { probeCountValue += 1 }
        return Self.generation
    }

    private func snapshotFor(table: ExplorerTable, request: ExplorerTableBrowseRequest) -> ExplorerTableSnapshot {
        lock.withLock {
            if let existing = snapshotsByOffset[request.offset] { return existing }
            let created = ExplorerTableSnapshot(
                table: table,
                columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")],
                rows: [["1"]],
                offset: request.offset,
                hasMore: request.offset == 0,
                schemaGeneration: Self.generation
            )
            snapshotsByOffset[request.offset] = created
            return created
        }
    }
}

@MainActor
final class RetainedPageNoRepublishTests: XCTestCase {
    private func settle() async {
        for _ in 0..<20 { await Task.yield() }
        try? await Task.sleep(for: .milliseconds(50))
    }

    private func makeLoadedViewModel(_ client: NoRepublishFakeClient) async -> ExplorerViewModel {
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        await settle()
        viewModel.select(table: client.table)
        await settle()
        XCTAssertNotNil(viewModel.loadedSnapshot, "expected an initially loaded page")
        return viewModel
    }

    /// Reloading the exact displayed page through the retained-session path
    /// (probe confirms, browse would be a no-op) must not re-publish
    /// `tableState`. Publishes are counted with a `$tableState` sink, which
    /// observes only `tableState` assignments — unlike `objectWillChange`,
    /// which also fires for unrelated properties such as filter rows.
    func testReloadingDisplayedPageDoesNotRepublishTableState() async throws {
        let client = NoRepublishFakeClient()
        let viewModel = await makeLoadedViewModel(client)
        XCTAssertEqual(client.sessionBrowseCount, 1)
        XCTAssertEqual(client.probeCount, 0)

        var tableStateEvents = 0
        var cancellables = Set<AnyCancellable>()
        viewModel.$tableState.sink { _ in tableStateEvents += 1 }.store(in: &cancellables)
        XCTAssertEqual(tableStateEvents, 1, "subscribing replays the current value exactly once")

        // Same table, same request, non-refresh: the probe confirms the
        // retained page and `displaysExactLoad` suppresses the assignment.
        viewModel.retryCurrentLoad()
        await settle()

        XCTAssertEqual(client.probeCount, 1, "the reload must still consult the session probe")
        XCTAssertEqual(client.sessionBrowseCount, 1, "a confirmed page must skip the FFI page transfer")
        XCTAssertEqual(tableStateEvents, 1, "re-displaying the identical page must not re-publish tableState")
        _ = cancellables
    }

    func testDifferentPageRepublishesTableStateWithTheNewSnapshot() async throws {
        let client = NoRepublishFakeClient()
        let viewModel = await makeLoadedViewModel(client)

        var tableStateEvents = 0
        var cancellables = Set<AnyCancellable>()
        viewModel.$tableState.sink { _ in tableStateEvents += 1 }.store(in: &cancellables)

        viewModel.nextPage()
        await settle()

        XCTAssertEqual(client.sessionBrowseCount, 2)
        let second = try XCTUnwrap(client.snapshot(offset: 25))
        XCTAssertEqual(viewModel.loadedSnapshot, second, "the displayed snapshot must be the newly fetched page")
        XCTAssertGreaterThan(tableStateEvents, 1, "showing a different page must re-publish tableState")
        _ = cancellables
    }
}

@MainActor
final class SnapshotSameLoadIdentityTests: XCTestCase {
    private var database: ExplorerDatabase { ExplorerDatabase(profileID: "p", name: "tenant") }
    private var table: ExplorerTable { ExplorerTable(database: database, name: "events") }
    private var otherTable: ExplorerTable { ExplorerTable(database: database, name: "users") }
    private var columns: [ExplorerColumn] {
        [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI")]
    }

    private func makeSnapshot(
        table: ExplorerTable? = nil,
        offset: Int = 0,
        loadedAt: Date = Date(timeIntervalSince1970: 1_000),
        schemaGeneration: UInt64 = 7,
        cells: [[ExplorerTableCell]] = [[.signedInteger(1)]],
        columns: [ExplorerColumn]? = nil,
        hasMore: Bool = false
    ) -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table ?? self.table,
            columns: columns ?? self.columns,
            cells: cells,
            offset: offset,
            hasMore: hasMore,
            schemaGeneration: schemaGeneration,
            loadedAt: loadedAt
        )
    }

    func testIdenticalSnapshotsAreTheSameLoad() {
        XCTAssertTrue(makeSnapshot().isSameLoad(as: makeSnapshot()))
    }

    func testEachIdentityFieldDifferenceBreaksSameLoad() {
        let base = makeSnapshot()
        XCTAssertFalse(base.isSameLoad(as: makeSnapshot(table: otherTable)), "table identity")
        XCTAssertFalse(base.isSameLoad(as: makeSnapshot(offset: 25)), "offset")
        XCTAssertFalse(
            base.isSameLoad(as: makeSnapshot(loadedAt: Date(timeIntervalSince1970: 2_000))),
            "loadedAt"
        )
        XCTAssertFalse(base.isSameLoad(as: makeSnapshot(schemaGeneration: 8)), "schemaGeneration")
        XCTAssertFalse(
            base.isSameLoad(as: makeSnapshot(cells: [[.signedInteger(1)], [.signedInteger(2)]])),
            "cells count"
        )
        XCTAssertFalse(
            base.isSameLoad(
                as: makeSnapshot(columns: columns + [
                    ExplorerColumn(name: "status", type: "VARCHAR", isNullable: true)
                ])
            ),
            "columns count"
        )
        XCTAssertFalse(base.isSameLoad(as: makeSnapshot(hasMore: true)), "hasMore")
    }

    func testSameCountsWithDifferentValuesAreStillTheSameLoad() {
        // isSameLoad is a fetch-identity check, not a value comparison: it
        // deliberately does not walk cell contents.
        let base = makeSnapshot()
        XCTAssertTrue(
            base.isSameLoad(as: makeSnapshot(cells: [[.text("changed", truncated: false)]])),
            "same cell counts with different values must compare true"
        )
        XCTAssertTrue(
            base.isSameLoad(
                as: makeSnapshot(columns: [
                    ExplorerColumn(name: "renamed", type: "TEXT", isNullable: true)
                ])
            ),
            "same column counts with different definitions must compare true"
        )
    }
}
