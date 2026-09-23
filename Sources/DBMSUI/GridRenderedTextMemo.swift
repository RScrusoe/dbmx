import DBMSFFI
import Foundation

/// Per-column timestamp rendering resolved once per page instead of once per
/// rendered cell. All inputs are `@Published`, so any mode, interpretation,
/// or data change rebuilds the plans on the next body evaluation.
public struct TimestampDisplayPlan: Sendable {
    private let kind: TimestampColumnKind
    private let interpretation: TimestampFormatter.Interpretation
    private let mode: TimestampDisplayMode
    private let formatter = TimestampFormatter()

    @MainActor
    public static func prepared(
        for snapshot: ExplorerTableSnapshot,
        viewModel: ExplorerViewModel
    ) -> [TimestampDisplayPlan?] {
        snapshot.columns.map { column in
            guard let mode = viewModel.effectiveTimestampMode(forColumn: column.name, ofTable: snapshot.table),
                  let kind = TimestampFormatter.kind(ofColumnType: column.type)
            else { return nil }
            return TimestampDisplayPlan(
                kind: kind,
                interpretation: viewModel.effectiveTimestampInterpretation(
                    forColumn: column.name,
                    ofTable: snapshot.table
                ),
                mode: mode
            )
        }
    }

    public func render(_ cell: ExplorerTableCell) -> String? {
        formatter.render(cell: cell, columnKind: kind, interpretation: interpretation, mode: mode)
    }

    /// Compact identity of one column plan for memo keys. Rendering is a pure
    /// function of these three values plus the cell, so equal signatures with
    /// equal cells render equal text.
    var signature: String {
        "\(kind.rawValue):\(mode.rawValue):\(interpretation.timeZoneIdentifier ?? "utc"):\(interpretation.isUnixEpoch ? 1 : 0)"
    }

    public static func signature(of plans: [TimestampDisplayPlan?]) -> String {
        plans.map { $0?.signature ?? "-" }.joined(separator: "|")
    }
}

/// Identity of one rendered grid page for the memo below. A row-filtered find
/// lens shares the source page but renders a different row set, so it carries
/// a different identity and never collides with the full-page entry.
public struct GridRenderedPageID: Sendable, Equatable {
    public let loadedAt: Date?
    public let tableID: String?
    public let columnsSignature: String
    public let rowCount: Int

    public init(snapshot: TableGridSnapshot) {
        loadedAt = snapshot.loadedAt
        tableID = snapshot.sourceTable?.id
        columnsSignature = snapshot.columns.map { "\($0.name)\($0.type)" }.joined(separator: "\u{1}")
        rowCount = snapshot.cells.count
    }
}

/// One bounded rendered-string matrix shared by the grid's cell renderer, the
/// column-width sampler, and the background find pass.
///
/// Without this, a timestamp-heavy page renders every cell up to three times
/// per install (cell render, width sampling, find matrix), and relative-mode
/// labels are never memoized anywhere. With it, the first consumer builds the
/// matrix once and the rest read it.
///
/// Bounds and lifetime: exactly one page entry (`maxRows` rows), replaced —
/// never grown — on every store, refused when the page exceeds `maxRows`
/// (callers fall back to direct per-cell rendering), and explicitly cleared on
/// page change, table switch, tab switch, and snapshot replacement. Nothing
/// here is written to SQLite.
public final class GridRenderedTextMemo: @unchecked Sendable {
    public static let maxRows = 200

    private struct Entry: Sendable {
        let pageID: GridRenderedPageID
        let generation: Int
        let plansSignature: String
        let matrix: [[String]]
    }

    private let lock = NSLock()
    private var entry: Entry?

    public init() {}

    /// Returns the cached matrix when it describes exactly this page,
    /// generation, and plan set. Otherwise nil; callers render directly.
    public func cached(
        pageID: GridRenderedPageID,
        generation: Int,
        plansSignature: String
    ) -> [[String]]? {
        lock.lock()
        defer { lock.unlock() }
        guard let entry,
              entry.pageID == pageID,
              entry.generation == generation,
              entry.plansSignature == plansSignature
        else { return nil }
        return entry.matrix
    }

    /// Stores one page matrix, evicting whatever was held. Pages larger than
    /// `maxRows` are refused and evict the previous entry so a huge page can
    /// never pin memory behind a stale small one.
    public func store(
        _ matrix: [[String]],
        pageID: GridRenderedPageID,
        generation: Int,
        plansSignature: String
    ) {
        lock.lock()
        defer { lock.unlock() }
        guard pageID.rowCount <= Self.maxRows, matrix.count <= Self.maxRows else {
            entry = nil
            return
        }
        entry = Entry(pageID: pageID, generation: generation, plansSignature: plansSignature, matrix: matrix)
    }

    /// Builds the matrix with `produce` on a miss, stores it, and returns it.
    /// Synchronous callers (cell render, width sampling) share one build.
    public func texts(
        pageID: GridRenderedPageID,
        generation: Int,
        plansSignature: String,
        produce: () -> [[String]]
    ) -> [[String]] {
        if let hit = cached(pageID: pageID, generation: generation, plansSignature: plansSignature) {
            return hit
        }
        let matrix = produce()
        store(matrix, pageID: pageID, generation: generation, plansSignature: plansSignature)
        return matrix
    }

    /// Drops the held page. Called on page change, table switch, tab switch,
    /// and snapshot replacement.
    public func clear() {
        lock.lock()
        defer { lock.unlock() }
        entry = nil
    }

    var hasEntry: Bool {
        lock.lock()
        defer { lock.unlock() }
        return entry != nil
    }

    var entryRowCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return entry?.matrix.count ?? 0
    }
}
