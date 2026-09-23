import DBMSFFI
import Foundation
import OSLog

/// Shared navigation-category logger for the one-line usage-cleanup record.
/// File-scoped (not MainActor-isolated) so the idle-task closures can log
/// without hopping actors.
private let usageCleanupLogger = Logger(subsystem: "dev.mydbms.prototype", category: "navigation")

/// Logs the single fixed-field line for one idle-only retention pass.
public func logUsageCleanup(_ result: UsageCleanupResult) {
    usageCleanupLogger.notice(
        "usage_cleanup rows_deleted=\(result.rowsDeleted, privacy: .public) bytes_reclaimed_estimate=\(result.bytesReclaimedEstimate, privacy: .public)"
    )
}

/// Idle-only, once-per-launch coordinator for usage-retention cleanup.
///
/// Cleanup never runs synchronously at startup and never on the query path:
/// it fires once, either 30 seconds after launch when no page or query is
/// in flight, or earlier when the app backgrounds while idle. A generation
/// token guards the timer against a racing background request so the cleanup
/// body runs at most once per launch.
public actor UsageCleanupCoordinator {
    public static let launchDelayNanoseconds: UInt64 = 30_000_000_000

    private var generation = 0
    private var didRun = false

    public init() {}

    /// Schedules the launch-delayed cleanup. The sleep and idle check are
    /// injectable so tests drive timing deterministically.
    public func scheduleIdleCleanup(
        sleep: @Sendable @escaping (UInt64) async -> Void = { try? await Task.sleep(nanoseconds: $0) },
        isIdle: @Sendable @escaping () async -> Bool,
        cleanup: @Sendable @escaping () async -> Void
    ) async {
        generation += 1
        let token = generation
        await sleep(Self.launchDelayNanoseconds)
        guard token == generation, !didRun, await isIdle() else { return }
        didRun = true
        await cleanup()
    }

    /// Requests cleanup from an app-background transition. Runs immediately
    /// when idle; otherwise the launch timer remains the only trigger.
    public func requestCleanupIfIdle(
        isIdle: @Sendable @escaping () async -> Bool,
        cleanup: @Sendable @escaping () async -> Void
    ) async {
        generation += 1
        guard !didRun, await isIdle() else { return }
        didRun = true
        await cleanup()
    }

    /// Invalidates a pending timer, e.g. on teardown in tests.
    public func invalidate() {
        generation += 1
    }

    public var hasRun: Bool { didRun }
}
