import Foundation
import DBMSFFI
import XCTest
@testable import DBMSUI

final class ApplicationLogSnapshotTests: XCTestCase {
    func testSnapshotUsesTheSecretSafeAppSubsystemAndBoundedRecentWindow() {
        XCTAssertEqual(ApplicationLogSnapshot.logExecutable.path, "/usr/bin/log")
        XCTAssertEqual(ApplicationLogSnapshot.commandArguments.first, "show")
        XCTAssertTrue(ApplicationLogSnapshot.commandArguments.contains("--last"))
        XCTAssertTrue(ApplicationLogSnapshot.commandArguments.contains("1h"))
        XCTAssertTrue(ApplicationLogSnapshot.commandArguments.contains("subsystem == \"dev.mydbms.prototype\""))
        XCTAssertFalse(ApplicationLogSnapshot.commandArguments.contains("--process"))
    }

    func testSnapshotRetentionKeepsOnlyTheNewestBoundedSet() throws {
        let fileManager = FileManager.default
        let directory = fileManager.temporaryDirectory
            .appendingPathComponent("mydbms-log-retention-\(UUID().uuidString)")
        try fileManager.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? fileManager.removeItem(at: directory) }

        for index in 0..<(ApplicationLogSnapshot.maximumSnapshotCount + 2) {
            let url = directory.appendingPathComponent("mydbms-\(String(format: "%02d", index)).log")
            try Data("log".utf8).write(to: url)
        }

        ApplicationLogSnapshot.pruneSnapshots(in: directory, fileManager: fileManager)

        let remaining = try fileManager.contentsOfDirectory(
            at: directory,
            includingPropertiesForKeys: nil,
            options: [.skipsHiddenFiles]
        )
        XCTAssertEqual(remaining.count, ApplicationLogSnapshot.maximumSnapshotCount)
        XCTAssertFalse(remaining.contains { $0.lastPathComponent == "mydbms-00.log" })
        XCTAssertFalse(remaining.contains { $0.lastPathComponent == "mydbms-01.log" })
    }
}

final class DiagnosticsBufferTests: XCTestCase {
    private func event(
        id: UInt64 = 0,
        duration: UInt64 = 10_000_000,
        outcome: DiagnosticsOutcome = .success,
        operation: DiagnosticsOperationKind = .query,
        sql: String = "SELECT 1"
    ) -> DiagnosticsEvent {
        DiagnosticsEvent(
            id: id,
            operation: operation,
            databaseName: "tenant_a",
            tableName: "events",
            durationNanoseconds: duration,
            outcome: outcome,
            rowsReturned: 3,
            bytesReturned: 120,
            cache: .hit,
            cacheBytes: 256,
            poolReused: true,
            sql: sql,
            parameters: "(?)",
            sensitiveParameters: "('secret')"
        )
    }

    func testCaptureOffHasNoRetainedEvents() {
        let buffer = DiagnosticsBuffer(maximumEvents: 10, maximumBytes: 16_000)
        buffer.record(event())

        let batch = buffer.snapshot(limit: 10)
        XCTAssertTrue(batch.events.isEmpty)
        XCTAssertEqual(batch.totalRecordedCount, 0)
        XCTAssertEqual(batch.captureState, .off)
    }

    func testPauseStopsRecordingAndResumeContinues() {
        let buffer = DiagnosticsBuffer(maximumEvents: 10, maximumBytes: 16_000)
        buffer.setCaptureEnabled(true)
        buffer.record(event(id: 1))
        buffer.setCapturePaused(true)
        buffer.record(event(id: 2))
        buffer.setCapturePaused(false)
        buffer.record(event(id: 3))

        XCTAssertEqual(buffer.snapshot(limit: 10).events.map(\.id), [1, 3])
    }

    func testRingBufferBoundsByEventCountAndReportsEvictions() {
        let buffer = DiagnosticsBuffer(maximumEvents: 2, maximumBytes: 16_000)
        buffer.setCaptureEnabled(true)
        (1...3).forEach { buffer.record(event(id: UInt64($0))) }

        let batch = buffer.snapshot(limit: 10)
        XCTAssertEqual(batch.events.map(\.id), [2, 3])
        XCTAssertEqual(batch.evictedCount, 1)
        XCTAssertEqual(batch.totalRecordedCount, 3)
    }

    func testOversizedEventIsDroppedWithoutBreakingByteBound() {
        let buffer = DiagnosticsBuffer(maximumEvents: 10, maximumBytes: 300)
        buffer.setCaptureEnabled(true)
        buffer.record(event(sql: String(repeating: "x", count: 1_000)))

        let batch = buffer.snapshot(limit: 10)
        XCTAssertTrue(batch.events.isEmpty)
        XCTAssertEqual(batch.droppedCount, 1)
        XCTAssertLessThanOrEqual(batch.retainedByteCount, 300)
    }
}

final class DiagnosticsSummaryTests: XCTestCase {
    private func event(_ duration: UInt64, outcome: DiagnosticsOutcome = .success) -> DiagnosticsEvent {
        DiagnosticsEvent(
            id: duration,
            operation: .query,
            durationNanoseconds: duration,
            outcome: outcome,
            rowsReturned: 2,
            bytesReturned: 10,
            cache: .miss,
            cacheEvictions: 1,
            poolReused: true,
            sql: "SELECT 1"
        )
    }

    func testSummaryComputesLatencyAndOperationalHealth() {
        let summary = DiagnosticsSummary(events: [
            event(10), event(20), event(30), event(40), event(100, outcome: .failure)
        ])

        XCTAssertEqual(summary.operationCount, 5)
        XCTAssertEqual(summary.queryCount, 5)
        XCTAssertEqual(summary.failureCount, 1)
        XCTAssertEqual(summary.totalRows, 10)
        XCTAssertEqual(summary.totalBytes, 50)
        XCTAssertEqual(summary.cacheMisses, 5)
        XCTAssertEqual(summary.cacheEvictions, 5)
        XCTAssertEqual(summary.poolReuses, 5)
        XCTAssertEqual(summary.p50Nanoseconds, 30)
        XCTAssertEqual(summary.p95Nanoseconds, 40)
        XCTAssertEqual(summary.maxNanoseconds, 100)
    }

    func testFilterSearchesContextAndSQLAndSupportsSlowFailures() {
        let error = DiagnosticsEvent(
            id: 1,
            operation: .browse,
            databaseName: "tenant_a",
            durationNanoseconds: 900_000_000,
            outcome: .failure,
            sql: "SELECT * FROM orders"
        )
        let other = DiagnosticsEvent(
            id: 2,
            operation: .query,
            databaseName: "tenant_b",
            durationNanoseconds: 1_000,
            sql: "SELECT 1"
        )

        var filter = DiagnosticsFilter(text: "orders", failuresOnly: true, slowOnly: true)
        XCTAssertTrue(filter.matches(error))
        XCTAssertFalse(filter.matches(other))
        filter = DiagnosticsFilter(operation: .query)
        XCTAssertFalse(filter.matches(error))
        XCTAssertTrue(filter.matches(other))
    }

    func testCacheSignalClassificationPrecedesPageAndCatalogClassification() {
        XCTAssertEqual(
            DiagnosticsOperationKind.classifyEngineLabel("table page cache hit"),
            .cache
        )
        XCTAssertEqual(
            DiagnosticsOperationKind.classifyEngineLabel("catalog cache miss"),
            .cache
        )
    }

    func testRawSQLCopyRequiresExplicitConfirmation() {
        let sql = "SELECT * FROM users WHERE email = 'person@example.com'"
        XCTAssertTrue(DiagnosticsSQLCopyPolicy.rawCopyRequiresConfirmation)
        XCTAssertNil(DiagnosticsSQLCopyPolicy.rawSQL(sql, confirmed: false))
        XCTAssertEqual(DiagnosticsSQLCopyPolicy.rawSQL(sql, confirmed: true), sql)
    }

    func testSummaryUsesEngineAggregateWhenOlderEventsAreNotRetained() {
        let aggregate = DiagnosticsAggregate(
            enabled: true,
            eventCount: 2_500,
            retainedBytes: 8_000,
            droppedEvents: 500,
            statementCount: 2_500,
            successCount: 2_491,
            errorCount: 4,
            timeoutCount: 2,
            cancelledCount: 3,
            rowsReturned: 9_000,
            columnsReturned: 12_000,
            bytesReturned: 700_000,
            cacheHits: 2_000,
            cacheMisses: 500,
            cacheEvictions: 7,
            poolReusedCount: 2_200,
            poolNewCount: 300,
            maximumDurationNanoseconds: 400_000_000,
            p50DurationNanoseconds: 20_000_000,
            p95DurationNanoseconds: 90_000_000,
            operationCounts: [DiagnosticsOperationCount(operation: "query", count: 2_300)]
        )

        let summary = DiagnosticsSummary(events: [], aggregate: aggregate)
        XCTAssertEqual(summary.operationCount, 2_500)
        XCTAssertEqual(summary.retainedEventCount, 2_500)
        XCTAssertEqual(summary.statementCount, 2_500)
        XCTAssertEqual(summary.queryCount, 2_500)
        XCTAssertEqual(summary.successCount, 2_491)
        XCTAssertEqual(summary.failureCount, 6)
        XCTAssertEqual(summary.timeoutCount, 2)
        XCTAssertEqual(summary.cacheHits, 2_000)
        XCTAssertEqual(summary.cacheEvictions, 7)
        XCTAssertEqual(summary.poolAcquisitions, 2_500)
        XCTAssertEqual(summary.p95Nanoseconds, 90_000_000)
        XCTAssertEqual(summary.columnsReturned, 12_000)
        XCTAssertEqual(summary.operationCounts, aggregate.operationCounts)
    }

    func testEventOnlySummaryPreservesOutcomesColumnsAndStableOperationMix() {
        func event(_ id: UInt64, operation: DiagnosticsOperationKind, outcome: DiagnosticsOutcome, columns: UInt64) -> DiagnosticsEvent {
            DiagnosticsEvent(
                id: id,
                operation: operation,
                durationNanoseconds: id,
                outcome: outcome,
                columnsReturned: columns,
                sql: "SELECT 1"
            )
        }

        let events = [
            event(1, operation: .query, outcome: .success, columns: 3),
            event(2, operation: .browse, outcome: .timeout, columns: 2),
            event(3, operation: .query, outcome: .failure, columns: 1),
            event(4, operation: .cache, outcome: .cancelled, columns: 0)
        ]
        let summary = DiagnosticsSummary(events: events)
        let reorderedSummary = DiagnosticsSummary(events: events.reversed())

        XCTAssertEqual(summary.successCount, 1)
        XCTAssertEqual(summary.timeoutCount, 1)
        XCTAssertEqual(summary.columnsReturned, 6)
        XCTAssertEqual(summary.operationCounts, [
            DiagnosticsOperationCount(operation: "browse", count: 1),
            DiagnosticsOperationCount(operation: "cache", count: 1),
            DiagnosticsOperationCount(operation: "query", count: 2)
        ])
        XCTAssertEqual(summary.operationCounts, reorderedSummary.operationCounts)
    }

    func testUnknownAggregateBytesAreNotPresentedAsKnownZero() {
        let aggregate = DiagnosticsAggregate(
            enabled: true,
            eventCount: 1,
            retainedBytes: 100,
            droppedEvents: 0,
            statementCount: 1,
            errorCount: 0,
            timeoutCount: 0,
            cancelledCount: 0,
            rowsReturned: 0,
            columnsReturned: 0,
            bytesReturned: nil,
            cacheHits: 0,
            cacheMisses: 0,
            cacheEvictions: 0,
            poolReusedCount: 0,
            poolNewCount: 0
        )

        let summary = DiagnosticsSummary(events: [], aggregate: aggregate)
        XCTAssertFalse(summary.totalBytesAvailable)
        XCTAssertFalse(summary.cacheBytesAvailable)
        XCTAssertEqual(summary.totalBytes, 0)
    }

    func testStatementCountExcludesEngineSignals() {
        let signal = DiagnosticsEvent(
            id: 1,
            operation: .cache,
            durationNanoseconds: 1,
            sql: "(engine signal: table page cache hit)"
        )
        let statement = DiagnosticsEvent(
            id: 2,
            operation: .query,
            durationNanoseconds: 1,
            sql: "SELECT 1"
        )

        let summary = DiagnosticsSummary(events: [signal, statement])
        XCTAssertEqual(summary.retainedEventCount, 2)
        XCTAssertEqual(summary.statementCount, 1)
    }
}

@MainActor
final class DiagnosticsStoreTests: XCTestCase {
    private actor TransportProbe {
        var enabledValues: [Bool] = []
        var snapshotCount = 0
        var clearCount = 0

        func setEnabled(_ enabled: Bool) {
            enabledValues.append(enabled)
        }

        func snapshot() -> DiagnosticsBatch {
            snapshotCount += 1
            return DiagnosticsBatch(events: [], captureState: .capturing)
        }

        func clear() {
            clearCount += 1
        }
    }

    private func waitForTransportToSettle() async {
        // Lifecycle methods intentionally launch detached-from-the-view
        // transport work. Yield a bounded amount of time for this test seam.
        for _ in 0..<20 {
            await Task.yield()
            try? await Task.sleep(for: .milliseconds(1))
        }
    }

    func testBoundValuesAreVisibleWhileCaptureIsEnabledAndDisableHidesThem() {
        let buffer = DiagnosticsBuffer()
        let store = DiagnosticsStore(buffer: buffer)
        store.enableCapture()
        buffer.record(
            DiagnosticsEvent(
                id: 1,
                operation: .query,
                durationNanoseconds: 1,
                sql: "SELECT ?",
                parameters: "(?)",
                sensitiveParameters: "('secret')"
            )
        )
        store.windowDidAppear()
        XCTAssertTrue(store.revealsSensitiveValues)
        XCTAssertEqual(store.events.first?.parameterDisplay(revealingSensitiveValues: store.revealsSensitiveValues), "('secret')")

        store.disableCapture()
        XCTAssertFalse(store.revealsSensitiveValues)
        XCTAssertEqual(store.captureState, .off)
    }

    func testDisableCaptureClearsSwiftTraceAndTransportTrace() async {
        let probe = TransportProbe()
        let transport = ClosureDiagnosticsClient(
            setEnabled: { enabled in await probe.setEnabled(enabled) },
            snapshot: { _ in await probe.snapshot() },
            clear: { await probe.clear() }
        )
        let buffer = DiagnosticsBuffer()
        let store = DiagnosticsStore(buffer: buffer)
        store.enableCapture()
        buffer.record(DiagnosticsEvent(id: 1, operation: .query, durationNanoseconds: 1, sql: "SELECT 1"))
        store.windowDidAppear()
        store.attach(transport: transport)

        store.disableCapture()
        await waitForTransportToSettle()

        XCTAssertEqual(store.captureState, .off)
        XCTAssertTrue(store.events.isEmpty)
        XCTAssertEqual(store.totalRecordedCount, 0)
        XCTAssertTrue(buffer.snapshot(limit: 10).events.isEmpty)
        let enabledValues = await probe.enabledValues
        let clearCount = await probe.clearCount
        XCTAssertEqual(enabledValues, [false])
        XCTAssertEqual(clearCount, 1)
    }

    func testVisiblePollingReturnsImmediatelyWhenCaptureIsOff() async {
        let probe = TransportProbe()
        let transport = ClosureDiagnosticsClient(
            setEnabled: { _ in },
            snapshot: { _ in await probe.snapshot() },
            clear: { }
        )
        let store = DiagnosticsStore(transport: transport)
        store.windowDidAppear()

        await store.pollWhileVisible()

        let snapshotCount = await probe.snapshotCount
        XCTAssertEqual(snapshotCount, 0)
    }

    func testEngineEventExplanationsDistinguishCacheFromSQL() {
        let cache = DiagnosticsEvent(
            id: 1,
            operation: .cache,
            operationName: "table_page_cache",
            durationNanoseconds: 1,
            sql: "(engine signal: table_page_cache)"
        )
        XCTAssertTrue(cache.explanation.contains("no SQL statement"))
        XCTAssertTrue(cache.explanation.contains("Rust"))

        let page = DiagnosticsEvent(
            id: 2,
            operation: .browse,
            operationName: "fetch table page",
            durationNanoseconds: 1,
            sql: "SELECT * FROM `items` LIMIT ?"
        )
        XCTAssertTrue(page.explanation.contains("UI → Rust → MySQL"))
    }

    func testClearResetsTimelineAndCountersButKeepsCaptureState() {
        let buffer = DiagnosticsBuffer()
        let store = DiagnosticsStore(buffer: buffer)
        store.enableCapture()
        buffer.record(DiagnosticsEvent(id: 1, operation: .browse, durationNanoseconds: 1, sql: "SELECT 1"))
        store.windowDidAppear()
        XCTAssertEqual(store.events.count, 1)

        store.clear()
        XCTAssertTrue(store.events.isEmpty)
        XCTAssertEqual(store.totalRecordedCount, 0)
        XCTAssertEqual(store.captureState, .capturing)
    }
}
