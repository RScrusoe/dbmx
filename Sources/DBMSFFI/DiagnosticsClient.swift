import Foundation
#if canImport(my_dbms_ffi)
import my_dbms_ffi
#endif

/// The lifecycle of the session-local diagnostics recorder. Capture is off at
/// process start and is never persisted as an application preference.
public enum DiagnosticsCaptureState: String, CaseIterable, Codable, Sendable, Equatable {
    case off
    case capturing
    case paused

    public var isCapturing: Bool { self == .capturing }
    public var displayName: String {
        switch self {
        case .off: "Capture Off"
        case .capturing: "Capture On"
        case .paused: "Capture Paused"
        }
    }
}

public enum DiagnosticsOperationKind: String, CaseIterable, Codable, Sendable, Equatable, Hashable, Identifiable {
    case connection
    case catalog
    case schema
    case browse
    case query
    case edit
    case export
    case autocomplete
    case cache
    case other

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .connection: "Connection"
        case .catalog: "Catalog"
        case .schema: "Schema"
        case .browse: "Browse"
        case .query: "Query"
        case .edit: "Edit"
        case .export: "Export"
        case .autocomplete: "Autocomplete"
        case .cache: "Cache"
        case .other: "Other"
        }
    }

    public var systemImage: String {
        switch self {
        case .connection: "bolt.horizontal.circle"
        case .catalog: "list.bullet.rectangle"
        case .schema: "rectangle.3.group"
        case .browse: "tablecells"
        case .query: "chevron.left.forwardslash.chevron.right"
        case .edit: "pencil"
        case .export: "square.and.arrow.up"
        case .autocomplete: "text.badge.checkmark"
        case .cache: "archivebox"
        case .other: "ellipsis.circle"
        }
    }
}

public enum DiagnosticsOutcome: String, Codable, Sendable, Equatable {
    case success
    case failure
    case timeout
    case cancelled

    public var displayName: String {
        switch self {
        case .success: "Success"
        case .failure: "Failed"
        case .timeout: "Timed out"
        case .cancelled: "Cancelled"
        }
    }

    public var systemImage: String {
        switch self {
        case .success: "checkmark.circle.fill"
        case .failure: "xmark.circle.fill"
        case .timeout: "clock.badge.exclamationmark"
        case .cancelled: "stop.circle.fill"
        }
    }
}

public enum DiagnosticsCacheResult: String, Codable, Sendable, Equatable {
    case notApplicable
    case hit
    case miss
    case retainedSnapshot
    case evicted

    public var displayName: String {
        switch self {
        case .notApplicable: "Not applicable"
        case .hit: "Cache hit"
        case .miss: "Cache miss"
        case .retainedSnapshot: "Retained snapshot"
        case .evicted: "Evicted"
        }
    }
}

public extension DiagnosticsOperationKind {
    /// Classifies an engine operation label for filtering without losing the
    /// original label shown in the timeline. Cache signals are checked first:
    /// labels such as "table page cache hit" are cache activity, not browse or
    /// catalog operations.
    static func classifyEngineLabel(_ rawValue: String) -> Self {
        let value = rawValue.lowercased()
        if value.contains("cache") {
            return .cache
        }
        if value.contains("connection") || value.contains("pool") {
            return .connection
        }
        if value.contains("catalog") || value.contains("database") || (value.contains("table") && value.contains("list")) {
            return .catalog
        }
        if value.contains("describe") || value.contains("schema") || value.contains("create table") {
            return .schema
        }
        if value.contains("browse") || value.contains("page") {
            return .browse
        }
        if value.contains("update") || value.contains("edit") {
            return .edit
        }
        if value.contains("export") {
            return .export
        }
        if value.contains("complete") || value.contains("autocomplete") {
            return .autocomplete
        }
        if value.contains("query") || value.contains("select") || value.contains("execute") {
            return .query
        }
        return .other
    }
}

/// SQL is intentionally never sanitized heuristically. A SQL template can
/// contain literals, comments, or dialect-specific syntax that a simplistic
/// masker could corrupt or falsely claim to protect. Callers must explicitly
/// confirm before copying the exact captured text.
public enum DiagnosticsSQLCopyPolicy {
    public static let rawCopyRequiresConfirmation = true

    public static func rawSQL(_ sql: String, confirmed: Bool) -> String? {
        confirmed ? sql : nil
    }
}

/// Optional client-side timing stages. The current engine only guarantees the
/// total operation duration, so consumers must not present these components
/// as a server/client waterfall unless each component is populated by the
/// engine.
public struct DiagnosticsTiming: Codable, Sendable, Equatable {
    public let poolWaitNanoseconds: UInt64
    public let prepareNanoseconds: UInt64
    public let serverNanoseconds: UInt64
    public let decodeNanoseconds: UInt64
    public let boundaryNanoseconds: UInt64

    public init(
        poolWaitNanoseconds: UInt64 = 0,
        prepareNanoseconds: UInt64 = 0,
        serverNanoseconds: UInt64 = 0,
        decodeNanoseconds: UInt64 = 0,
        boundaryNanoseconds: UInt64 = 0
    ) {
        self.poolWaitNanoseconds = poolWaitNanoseconds
        self.prepareNanoseconds = prepareNanoseconds
        self.serverNanoseconds = serverNanoseconds
        self.decodeNanoseconds = decodeNanoseconds
        self.boundaryNanoseconds = boundaryNanoseconds
    }

    public var totalNanoseconds: UInt64 {
        poolWaitNanoseconds
            &+ prepareNanoseconds
            &+ serverNanoseconds
            &+ decodeNanoseconds
            &+ boundaryNanoseconds
    }

    public var stages: [(name: String, nanoseconds: UInt64)] {
        [
            ("Pool acquire", poolWaitNanoseconds),
            ("Prepare", prepareNanoseconds),
            ("Server / fetch", serverNanoseconds),
            ("Decode", decodeNanoseconds),
            ("Rust ↔ Swift", boundaryNanoseconds)
        ]
    }
}

/// One bounded, ephemeral operation trace. Result-cell contents are
/// deliberately absent. Bound values exist only when capture is explicitly
/// enabled and remain in the bounded, memory-only trace.
public struct DiagnosticsEvent: Codable, Sendable, Equatable, Identifiable {
    public let id: UInt64
    public let recordedAt: Date
    public let operation: DiagnosticsOperationKind
    /// Preserves an engine-specific operation label when it does not map to
    /// one of the standard filter categories.
    public let operationName: String?
    public let profileName: String?
    public let databaseName: String?
    public let tableName: String?
    public let contextID: String?
    public let durationNanoseconds: UInt64
    public let outcome: DiagnosticsOutcome
    public let rowsReturned: UInt64?
    public let columnsReturned: UInt64?
    public let bytesReturned: UInt64?
    public let cache: DiagnosticsCacheResult
    public let cacheBytes: UInt64?
    public let cacheEvictions: UInt64
    public let poolReused: Bool?
    public let sql: String
    public let parameters: String
    public let sensitiveParameters: String?
    public let timing: DiagnosticsTiming
    public let parentID: UInt64?
    public let errorMessage: String?

    public init(
        id: UInt64,
        recordedAt: Date = Date(),
        operation: DiagnosticsOperationKind,
        operationName: String? = nil,
        profileName: String? = nil,
        databaseName: String? = nil,
        tableName: String? = nil,
        contextID: String? = nil,
        durationNanoseconds: UInt64,
        outcome: DiagnosticsOutcome = .success,
        rowsReturned: UInt64? = nil,
        columnsReturned: UInt64? = nil,
        bytesReturned: UInt64? = nil,
        cache: DiagnosticsCacheResult = .notApplicable,
        cacheBytes: UInt64? = nil,
        cacheEvictions: UInt64 = 0,
        poolReused: Bool? = nil,
        sql: String,
        parameters: String = "(none)",
        sensitiveParameters: String? = nil,
        timing: DiagnosticsTiming = DiagnosticsTiming(),
        parentID: UInt64? = nil,
        errorMessage: String? = nil
    ) {
        self.id = id
        self.recordedAt = recordedAt
        self.operation = operation
        self.operationName = operationName
        self.profileName = profileName
        self.databaseName = databaseName
        self.tableName = tableName
        self.contextID = contextID
        self.durationNanoseconds = durationNanoseconds
        self.outcome = outcome
        self.rowsReturned = rowsReturned
        self.columnsReturned = columnsReturned
        self.bytesReturned = bytesReturned
        self.cache = cache
        self.cacheBytes = cacheBytes
        self.cacheEvictions = cacheEvictions
        self.poolReused = poolReused
        self.sql = sql
        self.parameters = parameters
        self.sensitiveParameters = sensitiveParameters
        self.timing = timing
        self.parentID = parentID
        self.errorMessage = errorMessage
    }

    public var parameterDisplayWhenRedacted: String { parameters }
    public var hasSensitiveParameters: Bool { sensitiveParameters != nil }
    public var displayOperationName: String { operationName ?? operation.displayName }
    /// Engine signals (cache/pool notifications) have a display placeholder
    /// instead of SQL text. This keeps lifetime statement counts separate from
    /// the retained event ring.
    public var isSQLStatement: Bool {
        !sql.hasPrefix("(engine signal:") && operation != .cache
    }

    public func parameterDisplay(revealingSensitiveValues: Bool) -> String {
        guard revealingSensitiveValues, let sensitiveParameters else { return parameters }
        return sensitiveParameters
    }
}

/// A bounded transport response. ``events`` is ordered oldest-first and is
/// limited by the requested batch size. ``aggregate`` covers the complete
/// session even when the timeline ring has evicted older rows.
public struct DiagnosticsBatch: Codable, Sendable, Equatable {
    public let events: [DiagnosticsEvent]
    public let aggregate: DiagnosticsAggregate?
    public let droppedCount: UInt64
    public let evictedCount: UInt64
    public let retainedByteCount: UInt64
    public let totalRecordedCount: UInt64
    public let captureState: DiagnosticsCaptureState
    public let hasMore: Bool

    public init(
        events: [DiagnosticsEvent],
        aggregate: DiagnosticsAggregate? = nil,
        droppedCount: UInt64 = 0,
        evictedCount: UInt64 = 0,
        retainedByteCount: UInt64 = 0,
        totalRecordedCount: UInt64 = 0,
        captureState: DiagnosticsCaptureState = .off,
        hasMore: Bool = false
    ) {
        self.events = events
        self.aggregate = aggregate
        self.droppedCount = droppedCount
        self.evictedCount = evictedCount
        self.retainedByteCount = retainedByteCount
        self.totalRecordedCount = totalRecordedCount
        self.captureState = captureState
        self.hasMore = hasMore
    }
}

/// Aggregate counters supplied by the engine. Keeping these separate from
/// the retained event ring means the Stats-for-Nerds cards remain accurate
/// even after older timeline rows have been evicted for memory bounds.
public struct DiagnosticsAggregate: Codable, Sendable, Equatable {
    public let enabled: Bool
    public let eventCount: UInt64
    public let retainedBytes: UInt64
    public let recordedEvents: UInt64
    public let evictedEvents: UInt64
    public let oversizeDroppedEvents: UInt64
    public let contentionDroppedEvents: UInt64
    public let droppedEvents: UInt64
    public let statementCount: UInt64
    public let successCount: UInt64
    public let errorCount: UInt64
    public let timeoutCount: UInt64
    public let cancelledCount: UInt64
    public let rowsReturned: UInt64
    public let columnsReturned: UInt64
    public let bytesReturned: UInt64?
    public let totalDurationNanoseconds: UInt64?
    public let cacheHits: UInt64
    public let cacheMisses: UInt64
    public let cacheEvictions: UInt64
    public let poolReusedCount: UInt64
    public let poolNewCount: UInt64
    public let minimumDurationNanoseconds: UInt64?
    public let maximumDurationNanoseconds: UInt64?
    public let averageDurationNanoseconds: UInt64?
    public let p50DurationNanoseconds: UInt64?
    public let p95DurationNanoseconds: UInt64?
    public let operationCounts: [DiagnosticsOperationCount]

    public init(
        enabled: Bool,
        eventCount: UInt64,
        retainedBytes: UInt64,
        recordedEvents: UInt64 = 0,
        evictedEvents: UInt64 = 0,
        oversizeDroppedEvents: UInt64 = 0,
        contentionDroppedEvents: UInt64 = 0,
        droppedEvents: UInt64,
        statementCount: UInt64,
        successCount: UInt64 = 0,
        errorCount: UInt64,
        timeoutCount: UInt64,
        cancelledCount: UInt64,
        rowsReturned: UInt64,
        columnsReturned: UInt64,
        bytesReturned: UInt64?,
        totalDurationNanoseconds: UInt64? = nil,
        cacheHits: UInt64,
        cacheMisses: UInt64,
        cacheEvictions: UInt64,
        poolReusedCount: UInt64,
        poolNewCount: UInt64,
        minimumDurationNanoseconds: UInt64? = nil,
        maximumDurationNanoseconds: UInt64? = nil,
        averageDurationNanoseconds: UInt64? = nil,
        p50DurationNanoseconds: UInt64? = nil,
        p95DurationNanoseconds: UInt64? = nil,
        operationCounts: [DiagnosticsOperationCount] = []
    ) {
        self.enabled = enabled
        self.eventCount = eventCount
        self.retainedBytes = retainedBytes
        self.recordedEvents = recordedEvents
        self.evictedEvents = evictedEvents
        self.oversizeDroppedEvents = oversizeDroppedEvents
        self.contentionDroppedEvents = contentionDroppedEvents
        self.droppedEvents = droppedEvents
        self.statementCount = statementCount
        self.successCount = successCount
        self.errorCount = errorCount
        self.timeoutCount = timeoutCount
        self.cancelledCount = cancelledCount
        self.rowsReturned = rowsReturned
        self.columnsReturned = columnsReturned
        self.bytesReturned = bytesReturned
        self.totalDurationNanoseconds = totalDurationNanoseconds
        self.cacheHits = cacheHits
        self.cacheMisses = cacheMisses
        self.cacheEvictions = cacheEvictions
        self.poolReusedCount = poolReusedCount
        self.poolNewCount = poolNewCount
        self.minimumDurationNanoseconds = minimumDurationNanoseconds
        self.maximumDurationNanoseconds = maximumDurationNanoseconds
        self.averageDurationNanoseconds = averageDurationNanoseconds
        self.p50DurationNanoseconds = p50DurationNanoseconds
        self.p95DurationNanoseconds = p95DurationNanoseconds
        self.operationCounts = operationCounts
    }
}

public struct DiagnosticsOperationCount: Codable, Sendable, Equatable, Identifiable {
    public let operation: String
    public let count: UInt64

    public init(operation: String, count: UInt64) {
        self.operation = operation
        self.count = count
    }

    public var id: String { operation }
}

/// Narrow generated-boundary seam. The generated UniFFI names should be
/// adapted to this protocol in DBMSFFI; no SwiftUI type should depend on them.
public protocol DiagnosticsClient: Sendable {
    func setCaptureEnabled(_ enabled: Bool) async throws
    /// Returns the newest bounded events and current aggregate counters. The
    /// engine owns its cursor policy; Swift de-duplicates sequence IDs when a
    /// bounded newest-events snapshot overlaps a previous poll.
    func snapshotDiagnostics(limit: Int) async throws -> DiagnosticsBatch
    func clearDiagnostics() async throws
}

/// Closure adapter used by tests and by the eventual generated Rust adapter.
/// Keeping this here makes the transport contract testable before generated
/// bindings acquire their final names.
public struct ClosureDiagnosticsClient: DiagnosticsClient {
    public let setEnabled: @Sendable (Bool) async throws -> Void
    public let snapshot: @Sendable (Int) async throws -> DiagnosticsBatch
    public let clear: @Sendable () async throws -> Void

    public init(
        setEnabled: @escaping @Sendable (Bool) async throws -> Void,
        snapshot: @escaping @Sendable (Int) async throws -> DiagnosticsBatch,
        clear: @escaping @Sendable () async throws -> Void
    ) {
        self.setEnabled = setEnabled
        self.snapshot = snapshot
        self.clear = clear
    }

    public func setCaptureEnabled(_ enabled: Bool) async throws { try await setEnabled(enabled) }
    public func snapshotDiagnostics(limit: Int) async throws -> DiagnosticsBatch {
        try await snapshot(limit)
    }
    public func clearDiagnostics() async throws { try await clear() }
}

/// Production adapter for the generated Rust diagnostics methods. The
/// generated object is deliberately kept behind this DBMSFFI seam so the UI
/// only handles the bounded, redacted ``DiagnosticsBatch`` model.
public struct GeneratedDiagnosticsClient: DiagnosticsClient {
    private let setEnabled: @Sendable (Bool) async throws -> Void
    private let snapshot: @Sendable (Int) async throws -> DiagnosticsBatch
    private let clear: @Sendable () async throws -> Void

    init(
        setEnabled: @escaping @Sendable (Bool) async throws -> Void,
        snapshot: @escaping @Sendable (Int) async throws -> DiagnosticsBatch,
        clear: @escaping @Sendable () async throws -> Void
    ) {
        self.setEnabled = setEnabled
        self.snapshot = snapshot
        self.clear = clear
    }

    public func setCaptureEnabled(_ enabled: Bool) async throws {
        try await setEnabled(enabled)
    }

    public func snapshotDiagnostics(limit: Int) async throws -> DiagnosticsBatch {
        try await snapshot(limit)
    }

    public func clearDiagnostics() async throws {
        try await clear()
    }
}

public extension GeneratedDiagnosticsClient {
    /// The live diagnostics adapter shares the exact engine holder used by
    /// ``GeneratedExplorerClient.live``. Capture is therefore session-wide
    /// for the workspace and the Diagnostics window never observes a second
    /// engine.
    static var live: Self {
#if canImport(my_dbms_ffi)
        let holder = GeneratedExplorerClient.sharedLiveHolder
        return Self(
            setEnabled: { enabled in
                try await holder.run { engine in
                    engine.diagnosticsSetEnabled(enabled: enabled)
                }
            },
            snapshot: { limit in
                let boundedLimit = UInt32(clamping: min(max(limit, 1), 2_000))
                let record = try await holder.run { engine in
                    engine.diagnosticsSnapshot(limit: boundedLimit)
                }
                return diagnosticsBatch(from: record)
            },
            clear: {
                try await holder.run { engine in
                    engine.diagnosticsClear()
                }
            }
        )
#else
        return Self(
            setEnabled: { _ in throw ExplorerClientError.bindingsUnavailable },
            snapshot: { _ in throw ExplorerClientError.bindingsUnavailable },
            clear: { throw ExplorerClientError.bindingsUnavailable }
        )
#endif
    }
}

#if canImport(my_dbms_ffi)
private func diagnosticsBatch(from record: DiagnosticsSnapshotRecord) -> DiagnosticsBatch {
    let events = record.events.map(diagnosticsEvent)
    let stats = record.stats
    let aggregate = DiagnosticsAggregate(
        enabled: stats.enabled,
        eventCount: UInt64(stats.eventCount),
        retainedBytes: stats.retainedBytes,
        recordedEvents: stats.recordedEvents,
        evictedEvents: stats.evictedEvents,
        oversizeDroppedEvents: stats.oversizeDroppedEvents,
        contentionDroppedEvents: stats.contentionDroppedEvents,
        droppedEvents: stats.droppedEvents,
        statementCount: stats.statementCount,
        successCount: stats.successCount,
        errorCount: stats.errorCount,
        timeoutCount: stats.timeoutCount,
        // Cancellation is not emitted by the current engine schema.
        cancelledCount: 0,
        rowsReturned: stats.rowsReturned,
        columnsReturned: stats.columnsReturned,
        bytesReturned: stats.bytesReturned,
        totalDurationNanoseconds: stats.statementCount == 0
            ? nil
            : diagnosticsNanoseconds(stats.totalDurationUs),
        cacheHits: stats.cacheHits,
        cacheMisses: stats.cacheMisses,
        cacheEvictions: stats.cacheEvictions,
        poolReusedCount: stats.explorerReusedCount,
        poolNewCount: stats.explorerNewCount,
        minimumDurationNanoseconds: stats.minimumDurationUs.map(diagnosticsNanoseconds),
        maximumDurationNanoseconds: stats.maximumDurationUs.map(diagnosticsNanoseconds),
        averageDurationNanoseconds: stats.averageDurationUs.map(diagnosticsNanoseconds),
        p50DurationNanoseconds: stats.p50DurationUs.map(diagnosticsNanoseconds),
        p95DurationNanoseconds: stats.p95DurationUs.map(diagnosticsNanoseconds),
        operationCounts: stats.operationCounts.map {
            DiagnosticsOperationCount(operation: $0.operation, count: $0.count)
        }
    )

    return DiagnosticsBatch(
        events: events,
        aggregate: aggregate,
        droppedCount: stats.droppedEvents,
        evictedCount: stats.evictedEvents,
        retainedByteCount: stats.retainedBytes,
        totalRecordedCount: stats.recordedEvents,
        captureState: stats.enabled ? .capturing : .off,
        hasMore: false
    )
}

private func diagnosticsEvent(from record: DiagnosticsEventRecord) -> DiagnosticsEvent {
    let operation = DiagnosticsOperationKind.classifyEngineLabel(record.operation)
    let durationNanoseconds = diagnosticsNanoseconds(record.durationUs)
    let parameterDisplay: String = record.parameterCount == 0
        ? "(none)"
        : "\(record.parameterCount) bound parameter(s)"
    let capturedParameters = record.parameters.isEmpty
        ? nil
        : record.parameters.enumerated().map { "\($0.offset + 1): \($0.element)" }.joined(separator: "\n")
    let sql = record.sql ?? "(engine signal: \(record.operation))"

    return DiagnosticsEvent(
        id: record.sequence,
        recordedAt: Date(timeIntervalSince1970: Double(record.timestampMs) / 1_000),
        operation: operation,
        operationName: record.operation,
        databaseName: record.database,
        tableName: record.table,
        durationNanoseconds: durationNanoseconds,
        outcome: diagnosticsOutcome(record.outcome),
        rowsReturned: record.rows,
        columnsReturned: record.columns,
        bytesReturned: record.bytes,
        cache: diagnosticsCache(record.cacheState),
        cacheEvictions: record.cacheState == .eviction ? 1 : 0,
        poolReused: record.explorerReused,
        sql: sql,
        parameters: parameterDisplay,
        sensitiveParameters: capturedParameters,
        // The generated record guarantees total duration only. Do not map it
        // into a fake server stage or present a misleading timing waterfall.
        timing: DiagnosticsTiming(),
        errorMessage: record.errorKind.map { "Stable error category: \($0)" }
    )
}

private func diagnosticsNanoseconds(_ microseconds: UInt64) -> UInt64 {
    microseconds > UInt64.max / 1_000 ? UInt64.max : microseconds * 1_000
}

private func diagnosticsOutcome(_ value: DiagnosticsEventOutcome) -> DiagnosticsOutcome {
    switch value {
    case .success: .success
    case .error: .failure
    case .timeout: .timeout
    }
}

private func diagnosticsCache(_ value: DiagnosticsEventCacheState?) -> DiagnosticsCacheResult {
    switch value {
    case .hit: .hit
    case .miss: .miss
    case .eviction: .evicted
    case nil: .notApplicable
    }
}

#endif
