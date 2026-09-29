import Combine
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

    // MARK: No-republish regression pins

    private final class EmissionBox {
        var count = 0
    }

    private func sampleEvent(id: UInt64, sql: String = "SELECT 1") -> DiagnosticsEvent {
        DiagnosticsEvent(id: id, operation: .query, durationNanoseconds: 1_000, sql: sql)
    }

    private func sampleAggregate() -> DiagnosticsAggregate {
        DiagnosticsAggregate(
            enabled: true,
            eventCount: 10,
            retainedBytes: 1_000,
            droppedEvents: 0,
            statementCount: 10,
            errorCount: 0,
            timeoutCount: 0,
            cancelledCount: 0,
            rowsReturned: 10,
            columnsReturned: 2,
            bytesReturned: 500,
            cacheHits: 1,
            cacheMisses: 0,
            cacheEvictions: 0,
            poolReusedCount: 1,
            poolNewCount: 0
        )
    }

    private func subscribed(_ store: DiagnosticsStore, _ box: EmissionBox) -> AnyCancellable {
        store.objectWillChange.sink { _ in box.count += 1 }
    }

    func testReapplyingIdenticalBatchPublishesNothing() {
        let store = DiagnosticsStore()
        let batch = DiagnosticsBatch(
            events: [sampleEvent(id: 1), sampleEvent(id: 2, sql: "SELECT 2")],
            aggregate: sampleAggregate(),
            droppedCount: 1,
            evictedCount: 2,
            retainedByteCount: 300,
            totalRecordedCount: 5,
            captureState: .capturing
        )
        let emissions = EmissionBox()
        let cancellable = subscribed(store, emissions)

        store.apply(batch, append: false)
        XCTAssertGreaterThan(emissions.count, 0)

        emissions.count = 0
        store.apply(batch, append: false)
        store.apply(batch, append: true)
        XCTAssertEqual(emissions.count, 0)

        XCTAssertEqual(store.events, batch.events)
        XCTAssertEqual(store.droppedCount, 1)
        XCTAssertEqual(store.evictedCount, 2)
        XCTAssertEqual(store.retainedByteCount, 300)
        XCTAssertEqual(store.totalRecordedCount, 5)
        XCTAssertEqual(store.aggregate, batch.aggregate)
        _ = cancellable
    }

    func testBatchWithNewEventPublishes() {
        let store = DiagnosticsStore()
        let first = DiagnosticsBatch(events: [sampleEvent(id: 1)])
        let emissions = EmissionBox()
        let cancellable = subscribed(store, emissions)
        store.apply(first, append: false)

        emissions.count = 0
        let second = DiagnosticsBatch(events: [sampleEvent(id: 1), sampleEvent(id: 2)])
        store.apply(second, append: false)

        XCTAssertEqual(emissions.count, 1)
        XCTAssertEqual(store.events.map(\.id), [1, 2])
        _ = cancellable
    }

    func testMetadataOnlyChangePublishesExactlyOnce() {
        let store = DiagnosticsStore()
        let events = [sampleEvent(id: 1)]
        let emissions = EmissionBox()
        let cancellable = subscribed(store, emissions)
        store.apply(DiagnosticsBatch(events: events, droppedCount: 1), append: false)

        emissions.count = 0
        store.apply(DiagnosticsBatch(events: events, droppedCount: 2), append: false)

        XCTAssertEqual(emissions.count, 1)
        XCTAssertEqual(store.events, events)
        XCTAssertEqual(store.droppedCount, 2)
        XCTAssertEqual(store.evictedCount, 0)
        XCTAssertEqual(store.retainedByteCount, 0)
        XCTAssertEqual(store.totalRecordedCount, 0)
        XCTAssertNil(store.aggregate)
        _ = cancellable
    }

    func testCaptureStateOnlyDifferencePublishesNothing() {
        let store = DiagnosticsStore()
        let events = [sampleEvent(id: 1)]
        let emissions = EmissionBox()
        let cancellable = subscribed(store, emissions)
        store.apply(DiagnosticsBatch(events: events, captureState: .off), append: false)

        emissions.count = 0
        store.apply(DiagnosticsBatch(events: events, captureState: .capturing), append: true)

        // The store owns lifecycle state and deliberately ignores the batch field.
        XCTAssertEqual(emissions.count, 0)
        XCTAssertEqual(store.events, events)
        XCTAssertEqual(store.captureState, .off)
        _ = cancellable
    }

    func testAppendDropsDuplicateIDsInsteadOfAppendingTwice() {
        let store = DiagnosticsStore()
        store.apply(DiagnosticsBatch(events: [sampleEvent(id: 1), sampleEvent(id: 2)]), append: false)
        store.apply(
            DiagnosticsBatch(
                events: [sampleEvent(id: 2), sampleEvent(id: 3)],
                droppedCount: 4,
                totalRecordedCount: 9
            ),
            append: true
        )

        XCTAssertEqual(store.events.map(\.id), [1, 2, 3])
        XCTAssertEqual(store.droppedCount, 4)
        XCTAssertEqual(store.totalRecordedCount, 9)
    }

    func testAppendEvictsOldestBeyondMaximumEvents() {
        let store = DiagnosticsStore()
        let maximum = DiagnosticsBuffer.defaultMaximumEvents
        let existing = (1...maximum).map { sampleEvent(id: UInt64($0)) }
        store.apply(DiagnosticsBatch(events: existing), append: false)

        let fresh = ((maximum + 1)...(maximum + 5)).map { sampleEvent(id: UInt64($0)) }
        store.apply(DiagnosticsBatch(events: fresh), append: true)

        XCTAssertEqual(store.events.count, maximum)
        XCTAssertEqual(store.events.first?.id, 6)
        XCTAssertEqual(store.events.last?.id, UInt64(maximum + 5))
    }

    func testReplaceDoesNotMerge() {
        let store = DiagnosticsStore()
        store.apply(
            DiagnosticsBatch(events: [sampleEvent(id: 1), sampleEvent(id: 2)], droppedCount: 7),
            append: false
        )
        store.apply(DiagnosticsBatch(events: [sampleEvent(id: 3)], droppedCount: 0), append: false)

        XCTAssertEqual(store.events.map(\.id), [3])
        XCTAssertEqual(store.droppedCount, 0)
    }

    func testFilteredEventsMatchesManualFiltering() {
        let store = DiagnosticsStore()
        let first = sampleEvent(id: 1, sql: "SELECT * FROM orders")
        let second = sampleEvent(id: 2, sql: "SELECT 1")
        store.apply(DiagnosticsBatch(events: [first, second]), append: false)

        store.filter = DiagnosticsFilter()
        XCTAssertEqual(store.filteredEvents, store.events.filter { store.filter.matches($0) })
        XCTAssertEqual(store.filteredEvents.count, 2)

        store.filter = DiagnosticsFilter(text: "orders")
        XCTAssertEqual(store.filteredEvents, store.events.filter { store.filter.matches($0) })
        XCTAssertEqual(store.filteredEvents.map(\.id), [1])

        store.filter = DiagnosticsFilter(operation: .browse)
        XCTAssertEqual(store.filteredEvents, store.events.filter { store.filter.matches($0) })
        XCTAssertTrue(store.filteredEvents.isEmpty)
    }
}

/// Equivalence between the current case-insensitive search and the
/// pre-change lowercase-contains logic, plus the pass-through fast path.
final class DiagnosticsFilterEquivalenceTests: XCTestCase {
    private func legacyMatches(event: DiagnosticsEvent, text: String) -> Bool {
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return true }
        let needle = text.lowercased()
        return [
            event.displayOperationName,
            event.profileName,
            event.databaseName,
            event.tableName,
            event.sql,
            event.errorMessage
        ]
        .compactMap { $0?.lowercased() }
        .contains { $0.contains(needle) }
    }

    private func fixtureEvent() -> DiagnosticsEvent {
        DiagnosticsEvent(
            id: 7,
            operation: .browse,
            operationName: "Fetch Table Page",
            profileName: "Acme Prod",
            databaseName: "tenant_alpha",
            tableName: "OrderLines",
            durationNanoseconds: 5_000,
            sql: "SELECT id, total FROM OrderLines WHERE total > 100",
            errorMessage: "Connection timed out: café unavailable"
        )
    }

    func testSearchIsCaseInsensitiveAcrossEverySearchableField() {
        let event = fixtureEvent()
        let needles = [
            "tenant_alpha",
            "TENANT_ALPHA",
            "TeNaNt_AlPhA",
            "nant_al",
            "tenant",
            "alpha",
            "Acme Prod",
            "acme",
            "table page",
            "FETCH",
            "ORDERLINES",
            "where TOTAL",
            "TIMED OUT",
            "CAFÉ",
            "café",
            "cafe",
            "",
            "   ",
            " tenant_alpha ",
        ]
        for needle in needles {
            let filter = DiagnosticsFilter(text: needle)
            XCTAssertEqual(
                filter.matches(event),
                legacyMatches(event: event, text: needle),
                "needle: \(needle.debugDescription)"
            )
        }
        // Spot-check the fields the table above exercises.
        XCTAssertTrue(DiagnosticsFilter(text: "FETCH").matches(event))
        XCTAssertTrue(DiagnosticsFilter(text: "acme").matches(event))
        XCTAssertTrue(DiagnosticsFilter(text: "ALPHA").matches(event))
        XCTAssertTrue(DiagnosticsFilter(text: "orderlines").matches(event))
        XCTAssertTrue(DiagnosticsFilter(text: "WHERE total").matches(event))
        XCTAssertTrue(DiagnosticsFilter(text: "timed out").matches(event))
        XCTAssertFalse(DiagnosticsFilter(text: "cafe").matches(event))
        XCTAssertFalse(DiagnosticsFilter(text: " tenant_alpha ").matches(event))
    }

    func testEmptyOrWhitespaceTextMatchesEveryEvent() {
        let populated = fixtureEvent()
        let bare = DiagnosticsEvent(id: 1, operation: .query, durationNanoseconds: 1, sql: "SELECT 1")
        for text in ["", "   ", "\n\t "] {
            let filter = DiagnosticsFilter(text: text)
            XCTAssertTrue(filter.matches(populated), "text: \(text.debugDescription)")
            XCTAssertTrue(filter.matches(bare), "text: \(text.debugDescription)")
            XCTAssertEqual(filter.matches(bare), legacyMatches(event: bare, text: text))
        }
    }

    func testIsPassThroughOnlyWhenNothingNarrows() {
        XCTAssertTrue(DiagnosticsFilter().isPassThrough)
        XCTAssertTrue(DiagnosticsFilter(text: "   ").isPassThrough)
        XCTAssertFalse(DiagnosticsFilter(text: "x").isPassThrough)
        XCTAssertFalse(DiagnosticsFilter(operation: .query).isPassThrough)
        XCTAssertFalse(DiagnosticsFilter(failuresOnly: true).isPassThrough)
        XCTAssertFalse(DiagnosticsFilter(slowOnly: true).isPassThrough)
        XCTAssertFalse(DiagnosticsFilter(contextID: "ctx-1").isPassThrough)
    }
}
