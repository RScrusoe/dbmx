@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

private final class UsageCalls: @unchecked Sendable {
    private let lock = NSLock()
    private var browseRequests = 0
    private var completionCalls = 0
    private var summaries: [(tabCount: Int, durationMs: Int)] = []
    private var cleanups = 0

    func recordBrowse() { lock.withLock { browseRequests += 1 } }
    func recordCompletion() { lock.withLock { completionCalls += 1 } }
    func recordSummary(tabCount: Int, durationMs: Int) {
        lock.withLock { summaries.append((tabCount, durationMs)) }
    }
    func recordCleanup() { lock.withLock { cleanups += 1 } }

    var browseCount: Int { lock.withLock { browseRequests } }
    var completionCount: Int { lock.withLock { completionCalls } }
    var allSummaries: [(tabCount: Int, durationMs: Int)] { lock.withLock { summaries } }
    var cleanupCount: Int { lock.withLock { cleanups } }
}

private struct UsageFakeClient: ExplorerClient {
    let savedProfile: ExplorerProfile
    let database: ExplorerDatabase
    let table: ExplorerTable
    let calls: UsageCalls
    let settings: [String: String]

    init(settings: [String: String] = [:]) {
        let profile = ExplorerProfile(
            id: "profile-1", name: "Staging", host: "db.example.test", port: 3306,
            username: "reader", accessMode: .readOnly, tlsMode: .required
        )
        let database = ExplorerDatabase(profileID: profile.id, name: "tenant_a")
        self.savedProfile = profile
        self.database = database
        self.table = ExplorerTable(database: database, name: "events")
        self.calls = UsageCalls()
        self.settings = settings
    }

    func profiles() async throws -> [ExplorerProfile] { [savedProfile] }
    func save(profile: ExplorerProfileDraft) async throws -> ExplorerProfile { savedProfile }
    func delete(profileID: String) async throws {}
    func test(profile: ExplorerProfileDraft) async throws {}
    func searchDatabases(
        profileID: String,
        query: String,
        refresh: Bool
    ) async throws -> ExplorerCatalogResult<ExplorerDatabase> {
        .init(items: [database], hasMore: false)
    }
    func resolveDatabase(profileID: String, database: String) async throws -> ExplorerDatabase? {
        self.database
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
        calls.recordBrowse()
        return ExplorerTableSnapshot(
            table: table,
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            rows: [["1"]],
            offset: request.offset,
            hasMore: false
        )
    }
    func completeSQL(
        profileID: String,
        database: String,
        sql: String,
        caret: Int,
        activeTable: String?
    ) async throws -> [ExplorerSQLCompletion] {
        calls.recordCompletion()
        return []
    }
    func readAppSetting(key: String) async throws -> String? { settings[key] }
    func writeAppSetting(key: String, value: String) async throws {}
    func recordSessionRestoreSummary(tabCount: Int, durationMs: Int) async throws {
        calls.recordSummary(tabCount: tabCount, durationMs: durationMs)
    }
    func cleanupUsageEvents() async throws -> UsageCleanupResult {
        calls.recordCleanup()
        return UsageCleanupResult(rowsDeleted: 7, bytesReclaimedEstimate: 672)
    }
}

private struct UsageTimeout: Error {}

private final class RunCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0

    func increment() { lock.withLock { count += 1 } }
    var value: Int { lock.withLock { count } }
}

@MainActor
final class UsageLoggingTests: XCTestCase {
    private func settle() async {
        for _ in 0..<20 { await Task.yield() }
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
        throw UsageTimeout()
    }

    // MARK: - Coordinator

    func testCleanupRunsOnceAcrossTimerAndBackground() async {
        let coordinator = UsageCleanupCoordinator()
        let runs = RunCounter()
        await coordinator.scheduleIdleCleanup(
            sleep: { _ in },
            isIdle: { true },
            cleanup: { runs.increment() }
        )
        await coordinator.scheduleIdleCleanup(
            sleep: { _ in },
            isIdle: { true },
            cleanup: { runs.increment() }
        )
        await coordinator.requestCleanupIfIdle(
            isIdle: { true },
            cleanup: { runs.increment() }
        )
        XCTAssertEqual(runs.value, 1)
        let didRun = await coordinator.hasRun
        XCTAssertTrue(didRun)
    }

    func testCleanupSkipsWhenBusy() async {
        let coordinator = UsageCleanupCoordinator()
        let runs = RunCounter()
        await coordinator.scheduleIdleCleanup(
            sleep: { _ in },
            isIdle: { false },
            cleanup: { runs.increment() }
        )
        await coordinator.requestCleanupIfIdle(
            isIdle: { false },
            cleanup: { runs.increment() }
        )
        XCTAssertEqual(runs.value, 0)
        let didRun = await coordinator.hasRun
        XCTAssertFalse(didRun)
    }

    func testStaleTimerInvalidatedBeforeFiringNeverRuns() async {
        let coordinator = UsageCleanupCoordinator()
        let runs = RunCounter()
        // Invalidating from inside the sleep reentrantly bumps the generation
        // token, so the resuming timer must observe a stale token and skip.
        await coordinator.scheduleIdleCleanup(
            sleep: { [coordinator] _ in await coordinator.invalidate() },
            isIdle: { true },
            cleanup: { runs.increment() }
        )
        XCTAssertEqual(runs.value, 0)
    }

    // MARK: - No per-keystroke writes

    func testDraftEditsAndCompletionsNeverTouchUsageAPIs() async throws {
        let client = UsageFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(profile: client.savedProfile)
        viewModel.select(database: client.database)
        viewModel.select(table: client.table)
        await settle()

        // Draft keystrokes: new rows, per-keystroke value edits, and three
        // SQL completion bursts must not commit anything usage-visible.
        viewModel.addFilterRow()
        guard let rowID = viewModel.filterRows.last?.id else {
            XCTFail("filter bar should seed a draft row")
            return
        }
        viewModel.setFilterRowValue(rowID, value: "s")
        viewModel.setFilterRowValue(rowID, value: "se")
        viewModel.setFilterRowValue(rowID, value: "secret-typing")
        for _ in 0..<3 {
            _ = try await viewModel.completions(
                profileID: client.savedProfile.id,
                database: client.database.name,
                sql: "SEL",
                caretUTF8Offset: 3
            )
        }
        await settle()

        XCTAssertEqual(client.calls.completionCount, 3)
        XCTAssertEqual(client.calls.browseCount, 1, "only the table open browses")
        XCTAssertTrue(client.calls.allSummaries.isEmpty)
        XCTAssertEqual(client.calls.cleanupCount, 0)

        // An explicit Apply commits exactly one browse and still no direct
        // usage call: browse-adjacent logging lives engine-side.
        viewModel.applyFilters()
        _ = try await Self.waitUntil { client.calls.browseCount >= 2 ? true : nil }
        XCTAssertTrue(client.calls.allSummaries.isEmpty)
        XCTAssertEqual(client.calls.cleanupCount, 0)
    }

    // MARK: - Restore summary

    func testRestoreReportsSummaryOnceWithTabCount() async throws {
        let session = SavedSession(
            tabs: [
                SavedSessionTab(profileID: "profile-1", databaseName: "tenant_a", tableName: "events"),
                SavedSessionTab(profileID: "profile-1", databaseName: "tenant_a", tableName: "events"),
                SavedSessionTab(profileID: "", databaseName: nil, tableName: nil),
            ],
            activeTabIndex: 0
        )
        let client = UsageFakeClient(settings: [
            AppSettingKey.savedSession: session.encodedJSON() ?? ""
        ])
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        await viewModel.restoreLastSessionIfEnabled()

        let summaries = try await Self.waitUntil {
            client.calls.allSummaries.count == 1 ? client.calls.allSummaries : nil
        }
        XCTAssertEqual(summaries.count, 1)
        XCTAssertEqual(summaries[0].tabCount, 2)
        XCTAssertGreaterThanOrEqual(summaries[0].durationMs, 0)
        XCTAssertEqual(client.calls.cleanupCount, 0, "restore must not trigger cleanup")
    }

    // MARK: - Background trigger

    func testBackgroundingRunsIdleCleanupOnce() async throws {
        let client = UsageFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        XCTAssertTrue(viewModel.isWindowVisible)
        viewModel.isWindowVisible = false
        _ = try await Self.waitUntil { client.calls.cleanupCount == 1 ? true : nil }
        // The launch timer is still pending but the generation token plus the
        // once-per-launch flag prevent a second run from the same trigger.
        viewModel.isWindowVisible = true
        viewModel.isWindowVisible = false
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertEqual(client.calls.cleanupCount, 1)
    }
}
