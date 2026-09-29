import AppKit
import Combine
import DBMSFFI
import Foundation

/// An in-process ring buffer for diagnostics. The database engine should call
/// ``record(_:)`` only after its disabled fast path observes that capture is
/// enabled; when capture is off this object is not on the live query path.
public final class DiagnosticsBuffer: @unchecked Sendable {
    public static let defaultMaximumEvents = 2_000
    public static let defaultMaximumBytes = 8 * 1024 * 1024

    private let lock = NSLock()
    private let maximumEvents: Int
    private let maximumBytes: Int
    private var events: [DiagnosticsEvent] = []
    private var state: DiagnosticsCaptureState = .off
    private var nextID: UInt64 = 0
    private var droppedCount: UInt64 = 0
    private var evictedCount: UInt64 = 0
    private var retainedBytes = 0
    private var totalRecordedCount: UInt64 = 0

    public init(
        maximumEvents: Int = DiagnosticsBuffer.defaultMaximumEvents,
        maximumBytes: Int = DiagnosticsBuffer.defaultMaximumBytes
    ) {
        self.maximumEvents = max(1, maximumEvents)
        self.maximumBytes = max(1, maximumBytes)
        events.reserveCapacity(min(self.maximumEvents, 256))
    }

    public func setCaptureEnabled(_ enabled: Bool) {
        lock.lock()
        defer { lock.unlock() }
        state = enabled ? .capturing : .off
        if !enabled {
            clearLocked()
        }
    }

    public func setCapturePaused(_ paused: Bool) {
        lock.lock()
        defer { lock.unlock() }
        guard state != .off else { return }
        state = paused ? .paused : .capturing
    }

    public func captureState() -> DiagnosticsCaptureState {
        lock.lock()
        defer { lock.unlock() }
        return state
    }

    /// Records one event without ever waiting for the Diagnostics window. An
    /// oversized event is discarded and counted instead of violating the byte
    /// bound. No result-cell contents should be included in the event.
    public func record(_ event: DiagnosticsEvent) {
        lock.lock()
        defer { lock.unlock() }
        guard state == .capturing else { return }

        var event = event
        if event.id == 0 {
            nextID &+= 1
            event = event.withID(nextID)
        } else {
            nextID = max(nextID, event.id)
        }

        totalRecordedCount &+= 1
        let byteCount = Self.estimatedByteCount(of: event)
        guard byteCount <= maximumBytes else {
            droppedCount &+= 1
            return
        }

        while retainedBytes + byteCount > maximumBytes, let removed = events.first {
            events.removeFirst()
            retainedBytes -= Self.estimatedByteCount(of: removed)
            evictedCount &+= 1
        }
        events.append(event)
        retainedBytes += byteCount

        while events.count > maximumEvents {
            let removed = events.removeFirst()
            retainedBytes -= Self.estimatedByteCount(of: removed)
            evictedCount &+= 1
        }
    }

    public func clear() {
        lock.lock()
        defer { lock.unlock() }
        clearLocked()
    }

    private func clearLocked() {
        events.removeAll(keepingCapacity: true)
        droppedCount = 0
        evictedCount = 0
        retainedBytes = 0
        totalRecordedCount = 0
    }

    public func snapshot(afterEventID: UInt64? = nil, limit: Int = 250) -> DiagnosticsBatch {
        lock.lock()
        defer { lock.unlock() }

        let boundedLimit = min(max(1, limit), 2_000)
        let startIndex: Int
        if let afterEventID, let index = events.firstIndex(where: { $0.id == afterEventID }) {
            startIndex = index + 1
        } else {
            startIndex = 0
        }
        let endIndex = min(events.count, startIndex + boundedLimit)
        let result = startIndex < endIndex ? Array(events[startIndex..<endIndex]) : []
        return DiagnosticsBatch(
            events: result,
            droppedCount: droppedCount,
            evictedCount: evictedCount,
            retainedByteCount: UInt64(max(0, retainedBytes)),
            totalRecordedCount: totalRecordedCount,
            captureState: state,
            hasMore: endIndex < events.count
        )
    }

    private static func estimatedByteCount(of event: DiagnosticsEvent) -> Int {
        let strings = [
            event.profileName, event.databaseName, event.tableName, event.contextID,
            event.operationName, event.sql, event.parameters, event.sensitiveParameters, event.errorMessage
        ]
        return 256 + strings.compactMap { $0?.utf8.count }.reduce(0, +)
    }
}

private extension DiagnosticsEvent {
    func withID(_ id: UInt64) -> DiagnosticsEvent {
        DiagnosticsEvent(
            id: id,
            recordedAt: recordedAt,
            operation: operation,
            operationName: operationName,
            profileName: profileName,
            databaseName: databaseName,
            tableName: tableName,
            contextID: contextID,
            durationNanoseconds: durationNanoseconds,
            outcome: outcome,
            rowsReturned: rowsReturned,
            columnsReturned: columnsReturned,
            bytesReturned: bytesReturned,
            cache: cache,
            cacheBytes: cacheBytes,
            cacheEvictions: cacheEvictions,
            poolReused: poolReused,
            sql: sql,
            parameters: parameters,
            sensitiveParameters: sensitiveParameters,
            timing: timing,
            parentID: parentID,
            errorMessage: errorMessage
        )
    }
}

public struct DiagnosticsFilter: Sendable, Equatable {
    public var text: String = ""
    public var operation: DiagnosticsOperationKind?
    public var failuresOnly = false
    public var slowOnly = false
    public var slowThresholdNanoseconds: UInt64 = 500_000_000
    public var contextID: String?

    public init(
        text: String = "",
        operation: DiagnosticsOperationKind? = nil,
        failuresOnly: Bool = false,
        slowOnly: Bool = false,
        slowThresholdNanoseconds: UInt64 = 500_000_000,
        contextID: String? = nil
    ) {
        self.text = text
        self.operation = operation
        self.failuresOnly = failuresOnly
        self.slowOnly = slowOnly
        self.slowThresholdNanoseconds = slowThresholdNanoseconds
        self.contextID = contextID
    }

    public func matches(_ event: DiagnosticsEvent) -> Bool {
        guard operation == nil || operation == event.operation else { return false }
        guard !failuresOnly || event.outcome != .success else { return false }
        guard !slowOnly || event.durationNanoseconds >= slowThresholdNanoseconds else { return false }
        guard contextID == nil || contextID == event.contextID else { return false }
        guard hasSearchText else { return true }
        return Self.searchableFields(of: event).contains { field in
            field.range(of: text, options: .caseInsensitive) != nil
        }
    }

    var hasSearchText: Bool {
        !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    /// True when no criterion narrows the list, so callers can skip per-event work.
    var isPassThrough: Bool {
        operation == nil && !failuresOnly && !slowOnly && contextID == nil && !hasSearchText
    }

    private static func searchableFields(of event: DiagnosticsEvent) -> [String] {
        [
            event.displayOperationName,
            event.profileName,
            event.databaseName,
            event.tableName,
            event.sql,
            event.errorMessage
        ].compactMap { $0 }
    }
}

public struct DiagnosticsSummary: Sendable, Equatable {
    public let operationCount: Int
    public let queryCount: Int
    public let successCount: Int
    public let failureCount: Int
    public let timeoutCount: Int
    public let cancellationCount: Int
    public let totalRows: UInt64
    public let columnsReturned: UInt64
    public let totalBytes: UInt64
    public let totalBytesAvailable: Bool
    public let cacheHits: Int
    public let cacheMisses: Int
    public let cacheBytes: UInt64
    public let cacheBytesAvailable: Bool
    public let cacheEvictions: UInt64
    public let poolAcquisitions: Int
    public let poolReuses: Int
    public let poolTelemetryAvailable: Bool
    public let p50Nanoseconds: UInt64?
    public let p95Nanoseconds: UInt64?
    public let maxNanoseconds: UInt64?
    public let operationCounts: [DiagnosticsOperationCount]

    /// Honest names for the two different populations represented by the
    /// recorder. The aliases above remain source-compatible with existing
    /// callers, while the UI uses these names to avoid implying that every
    /// retained event is a user query.
    public var retainedEventCount: Int { operationCount }
    public var statementCount: Int { queryCount }

    public init(events: [DiagnosticsEvent], aggregate: DiagnosticsAggregate? = nil) {
        if let aggregate {
            operationCount = Int(min(aggregate.eventCount, UInt64(Int.max)))
            queryCount = Int(min(aggregate.statementCount, UInt64(Int.max)))
            successCount = Int(min(aggregate.successCount, UInt64(Int.max)))
            failureCount = Int(min(aggregate.errorCount + aggregate.timeoutCount, UInt64(Int.max)))
            timeoutCount = Int(min(aggregate.timeoutCount, UInt64(Int.max)))
            cancellationCount = Int(min(aggregate.cancelledCount, UInt64(Int.max)))
            totalRows = aggregate.rowsReturned
            columnsReturned = aggregate.columnsReturned
            totalBytes = aggregate.bytesReturned ?? events.compactMap(\.bytesReturned).reduce(0, &+)
            cacheHits = Int(min(aggregate.cacheHits, UInt64(Int.max)))
            cacheMisses = Int(min(aggregate.cacheMisses, UInt64(Int.max)))
            // The current engine reports retained diagnostics bytes rather
            // than a separate cache byte total. Event-level cache bytes are
            // still used when available from a richer connector.
            cacheBytes = events.compactMap(\.cacheBytes).reduce(0, &+)
            cacheBytesAvailable = !events.isEmpty && events.contains { $0.cacheBytes != nil }
            totalBytesAvailable = aggregate.bytesReturned != nil || events.contains { $0.bytesReturned != nil }
            cacheEvictions = aggregate.cacheEvictions
            poolAcquisitions = Int(min(aggregate.poolReusedCount + aggregate.poolNewCount, UInt64(Int.max)))
            poolReuses = Int(min(aggregate.poolReusedCount, UInt64(Int.max)))
            poolTelemetryAvailable = aggregate.poolReusedCount + aggregate.poolNewCount > 0
            p50Nanoseconds = aggregate.p50DurationNanoseconds
            p95Nanoseconds = aggregate.p95DurationNanoseconds
            maxNanoseconds = aggregate.maximumDurationNanoseconds
            operationCounts = Self.stableOperationCounts(aggregate.operationCounts)
            return
        }

        operationCount = events.count
        queryCount = events.filter(\.isSQLStatement).count
        successCount = events.filter { $0.outcome == .success }.count
        failureCount = events.filter { $0.outcome == .failure || $0.outcome == .timeout }.count
        timeoutCount = events.filter { $0.outcome == .timeout }.count
        cancellationCount = events.filter { $0.outcome == .cancelled }.count
        totalRows = events.compactMap(\.rowsReturned).reduce(0, &+)
        columnsReturned = events.compactMap(\.columnsReturned).reduce(0, &+)
        totalBytes = events.compactMap(\.bytesReturned).reduce(0, &+)
        totalBytesAvailable = events.contains { $0.bytesReturned != nil }
        cacheHits = events.filter { $0.cache == .hit || $0.cache == .retainedSnapshot }.count
        cacheMisses = events.filter { $0.cache == .miss }.count
        cacheBytes = events.compactMap(\.cacheBytes).reduce(0, &+)
        cacheBytesAvailable = events.contains { $0.cacheBytes != nil }
        cacheEvictions = events.map(\.cacheEvictions).reduce(0, &+)
        poolAcquisitions = events.filter { $0.poolReused != nil }.count
        poolReuses = events.filter { $0.poolReused == true }.count
        poolTelemetryAvailable = events.contains { $0.poolReused != nil }

        let durations = events.map(\.durationNanoseconds).sorted()
        p50Nanoseconds = Self.percentile(durations, percentage: 50)
        p95Nanoseconds = Self.percentile(durations, percentage: 95)
        maxNanoseconds = durations.last
        operationCounts = Self.operationCounts(from: events)
    }

    private static func operationCounts(from events: [DiagnosticsEvent]) -> [DiagnosticsOperationCount] {
        let counts = events.reduce(into: [String: UInt64]()) { counts, event in
            counts[event.operation.rawValue, default: 0] &+= 1
        }
        return counts.map { DiagnosticsOperationCount(operation: $0.key, count: $0.value) }
            .sorted { $0.operation < $1.operation }
    }

    private static func stableOperationCounts(_ counts: [DiagnosticsOperationCount]) -> [DiagnosticsOperationCount] {
        counts.sorted { lhs, rhs in
            if lhs.operation == rhs.operation {
                return lhs.count < rhs.count
            }
            return lhs.operation < rhs.operation
        }
    }

    private static func percentile(_ values: [UInt64], percentage: Int) -> UInt64? {
        guard !values.isEmpty else { return nil }
        let index = ((values.count - 1) * percentage) / 100
        return values[index]
    }
}

@MainActor
public final class DiagnosticsStore: ObservableObject {
    public static let shared = DiagnosticsStore()

    public let buffer: DiagnosticsBuffer
    private var transport: (any DiagnosticsClient)?
    private var lastEventID: UInt64?
    private var isWindowVisible = false
    private var lifecycleGeneration: UInt64 = 0

    @Published public private(set) var captureState: DiagnosticsCaptureState = .off
    @Published public private(set) var events: [DiagnosticsEvent] = []
    @Published public private(set) var droppedCount: UInt64 = 0
    @Published public private(set) var evictedCount: UInt64 = 0
    @Published public private(set) var retainedByteCount: UInt64 = 0
    @Published public private(set) var totalRecordedCount: UInt64 = 0
    @Published public private(set) var aggregate: DiagnosticsAggregate?
    @Published public private(set) var selectedEventID: UInt64?
    @Published public private(set) var revealsSensitiveValues = false
    @Published public var filter = DiagnosticsFilter()
    @Published public private(set) var transportError: String?

    public init(
        buffer: DiagnosticsBuffer = DiagnosticsBuffer(),
        transport: (any DiagnosticsClient)? = nil
    ) {
        self.buffer = buffer
        self.transport = transport
        captureState = buffer.captureState()
    }

    /// Installs the generated engine adapter after application startup. This
    /// keeps generated UniFFI symbols out of the UI and lets tests use the
    /// local buffer without creating a database engine.
    public func attach(transport: any DiagnosticsClient) {
        self.transport = transport
    }

    public var filteredEvents: [DiagnosticsEvent] {
        filter.isPassThrough ? events : events.filter { filter.matches($0) }
    }

    public var summary: DiagnosticsSummary { DiagnosticsSummary(events: events, aggregate: aggregate) }

    public func select(_ event: DiagnosticsEvent?) {
        selectedEventID = event?.id
    }

    public func clearSelection() {
        selectedEventID = nil
    }

    public func enableCapture() {
        lifecycleGeneration &+= 1
        captureState = .capturing
        revealsSensitiveValues = true
        buffer.setCaptureEnabled(true)
        Task { [transport] in
            try? await transport?.setCaptureEnabled(true)
        }
    }

    public func disableCapture() {
        lifecycleGeneration &+= 1
        captureState = .off
        buffer.setCaptureEnabled(false)
        clearLocalState()
        revealsSensitiveValues = false
        Task { [transport] in
            guard let transport else { return }
            // Stopping capture is also the privacy boundary: clear the Rust
            // recorder after disabling it so in-flight producer spans cannot
            // repopulate the retained session trace.
            try? await transport.setCaptureEnabled(false)
            try? await transport.clearDiagnostics()
        }
    }

    public func togglePause() {
        let paused = captureState == .capturing
        captureState = paused ? .paused : .capturing
        buffer.setCapturePaused(paused)
        Task { [transport] in
            // The engine exposes one enabled bit. Pause is represented in the
            // UI while mapping to that same bit so paused capture produces no
            // producer-side diagnostics overhead.
            try? await transport?.setCaptureEnabled(!paused)
        }
    }

    public func clear() {
        lifecycleGeneration &+= 1
        clearLocalState()
        Task { [transport] in
            try? await transport?.clearDiagnostics()
        }
    }

    private func clearLocalState() {
        buffer.clear()
        events.removeAll(keepingCapacity: true)
        droppedCount = 0
        evictedCount = 0
        retainedByteCount = 0
        totalRecordedCount = 0
        aggregate = nil
        lastEventID = nil
        selectedEventID = nil
        revealsSensitiveValues = false
        transportError = nil
    }

    public func revealSensitiveValuesAfterConfirmation() {
        guard events.contains(where: \.hasSensitiveParameters) else { return }
        revealsSensitiveValues = true
    }

    public func hideSensitiveValues() {
        revealsSensitiveValues = false
    }

    public func windowDidAppear() {
        isWindowVisible = true
        refreshFromBuffer()
    }

    public func windowDidDisappear() {
        isWindowVisible = false
    }

    /// The view owns this task through its `.task` modifier. It polls only
    /// while the window is visible and is bounded to one small batch per tick.
    public func pollWhileVisible() async {
        // Capture-off (and paused capture, whose engine bit is also off) is a
        // true idle state. The view keys this task by capture state so a later
        // enable/resume starts a fresh polling task without a timer waking in
        // the meantime.
        guard isWindowVisible, captureState == .capturing else { return }
        while !Task.isCancelled, isWindowVisible, captureState == .capturing {
            await pollOnce()
            try? await Task.sleep(for: .milliseconds(250))
        }
    }

    public func pollOnce() async {
        guard isWindowVisible, captureState == .capturing else { return }
        let generation = lifecycleGeneration
        if let transport {
            do {
                let batch = try await transport.snapshotDiagnostics(limit: 250)
                guard isWindowVisible, captureState == .capturing, lifecycleGeneration == generation else {
                    return
                }
                apply(batch, append: true)
            } catch {
                guard lifecycleGeneration == generation else { return }
                transportError = error.localizedDescription
            }
        } else if captureState != .off {
            refreshFromBuffer()
        }
    }

    private func refreshFromBuffer() {
        let batch = buffer.snapshot(limit: DiagnosticsBuffer.defaultMaximumEvents)
        events = batch.events
        applyMetadata(from: batch)
        lastEventID = events.last?.id
        if let selectedEventID, !events.contains(where: { $0.id == selectedEventID }) {
            self.selectedEventID = nil
        }
    }

    func apply(_ batch: DiagnosticsBatch, append: Bool) {
        if append {
            let existingIDs = Set(events.map(\.id))
            let fresh = batch.events.filter { !existingIDs.contains($0.id) }
            if !fresh.isEmpty {
                var merged = events
                merged.append(contentsOf: fresh)
                if merged.count > DiagnosticsBuffer.defaultMaximumEvents {
                    merged.removeFirst(merged.count - DiagnosticsBuffer.defaultMaximumEvents)
                }
                events = merged
            }
        } else if events != batch.events {
            events = batch.events
        }
        applyMetadata(from: batch)
        lastEventID = events.last?.id ?? lastEventID
    }

    /// The store owns the UI lifecycle state (capture state is never taken from
    /// a batch), so a stale "disabled" snapshot cannot race an async enable.
    /// Each `@Published` write invalidates every observing view, and the
    /// window polls every 250 ms; an idle poll must therefore publish nothing.
    private func applyMetadata(from batch: DiagnosticsBatch) {
        if droppedCount != batch.droppedCount { droppedCount = batch.droppedCount }
        if evictedCount != batch.evictedCount { evictedCount = batch.evictedCount }
        if retainedByteCount != batch.retainedByteCount { retainedByteCount = batch.retainedByteCount }
        if totalRecordedCount != batch.totalRecordedCount { totalRecordedCount = batch.totalRecordedCount }
        if aggregate != batch.aggregate { aggregate = batch.aggregate }
    }
}

public extension DiagnosticsEvent {
    var contextTitle: String {
        let parts = [profileName, databaseName, tableName].compactMap { $0 }
        return parts.isEmpty ? "No database context" : parts.joined(separator: " · ")
    }

    var durationDisplay: String {
        DiagnosticsFormatting.duration(durationNanoseconds)
    }

    var explanation: String {
        switch displayOperationName {
        case "table_page_cache":
            return "Rust served this table page from its retained browse-session cache. The UI asked for the page, but no SQL statement was sent to MySQL. A hit means faster navigation back to recently viewed data."
        case "schema_cache", "table_catalog_cache", "database_catalog_cache":
            return "Rust resolved schema or catalog data from a bounded cache instead of fetching it again. The UI requested metadata; MySQL is involved only on a cache miss or explicit refresh."
        case "explorer_pool_acquire":
            return "The Swift UI requested database work and Rust acquired or reused its per-profile explorer object. This describes engine-level reuse; it does not prove whether the MySQL driver reused a physical network connection."
        case "fetch table page":
            return "Rust built and executed the paginated SELECT shown below, then decoded a bounded result page for the UI. UI → Rust → MySQL are all involved; filters, limit, and offset appear as ordered bound values."
        case "prepare query":
            return "Rust asked MySQL to prepare and validate the statement before execution. This can expose invalid SQL early and lets the driver reuse its prepared-statement machinery."
        case "run query":
            return "Rust sent this user-entered statement to MySQL and decoded its bounded result for the UI. The duration shown is end-to-end connector time, not server execution time alone."
        case "list databases", "resolve database", "list tables":
            return "Rust queried MySQL's information_schema to resolve navigation data for the UI. The SQL template and its ordered bound values are shown below."
        case "describe table", "describe table indexes", "describe table statistics", "describe primary key", "show create table":
            return "Rust queried MySQL metadata needed to describe this table, its keys, or storage details. The UI uses this information for columns, browsing, and safe row actions."
        case "read table cell":
            return "Rust executed a primary-key-bounded SELECT to load one complete cell value for the detail panel. The ordered values identify the selected row without interpolating them into SQL."
        case "update table cell":
            return "Rust executed a primary-key-bounded UPDATE after client policy checks. The first bound value is the new cell value; the remaining values identify the target row."
        case "select database":
            return "Rust selected the active MySQL database on a connection before preparing or running the requested statement. This is connector setup work, not a result-producing query."
        case "test connection":
            return "Rust sent a minimal SELECT 1 through the MySQL driver to verify that the profile can connect and execute a statement."
        default:
            if isSQLStatement {
                return "The UI requested database work, Rust executed this bounded SQL operation through the MySQL driver, and returned typed data or an error. SQL and ordered bound values below show exactly what the client supplied."
            }
            return "This is an internal Rust engine signal recorded while serving a UI request. It describes cache, lifecycle, or coordination work and does not necessarily represent a SQL statement sent to MySQL."
        }
    }
}

enum DiagnosticsFormatting {
    static func duration(_ nanoseconds: UInt64?) -> String {
        guard let nanoseconds else { return "—" }
        if nanoseconds < 1_000_000 {
            return "\(max(1, nanoseconds / 1_000)) µs"
        }
        if nanoseconds < 1_000_000_000 {
            return String(format: "%.1f ms", Double(nanoseconds) / 1_000_000)
        }
        return String(format: "%.2f s", Double(nanoseconds) / 1_000_000_000)
    }

    static func count(_ value: UInt64?) -> String {
        guard let value else { return "—" }
        return value.formatted()
    }

    static func bytes(_ value: UInt64?) -> String {
        guard let value else { return "—" }
        return ByteCountFormatter.string(fromByteCount: Int64(value), countStyle: .file)
    }
}
