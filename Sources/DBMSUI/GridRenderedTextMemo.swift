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
public struct GridRenderedPageID: Sendable, Equatable, Hashable {
    public let loadedAt: Date?
    public let tableID: String?
    public let columnsSignature: String
    public let rowCount: Int
    /// Source row each rendered row came from, for a row-filtered lens.
    ///
    /// Row count alone cannot identify a filtered page: two searches matching
    /// the same number of rows would share one entry and the grid would keep
    /// painting the first search's text.
    public let sourceRowIndices: [Int]

    public init(snapshot: TableGridSnapshot) {
        loadedAt = snapshot.loadedAt
        tableID = snapshot.sourceTable?.id
        columnsSignature = snapshot.columns.map { "\($0.name)\($0.type)" }.joined(separator: "\u{1}")
        rowCount = snapshot.cells.count
        sourceRowIndices = snapshot.sourceRowIndices ?? []
    }
}

/// One bounded rendered-string matrix per recently seen page, shared by the
/// grid's cell renderer, the column-width sampler, and the background find
/// pass.
///
/// Without this, a timestamp-heavy page renders every cell up to three times
/// per install (cell render, width sampling, find matrix), and relative-mode
/// labels are never memoized anywhere. With it, the first consumer builds the
/// matrix once and the rest read it.
///
/// Bounds and lifetime: at most `maximumPages` page entries (`maxRows` rows
/// each), evicted least-recently-used first — never grown — refused when a
/// page exceeds `maxRows` (callers fall back to direct per-cell rendering).
/// Entries are keyed by page, generation, and plan set, so switching tabs
/// between already-seen pages hits instead of rebuilding on the main thread.
/// Nothing here is written to SQLite.
public final class GridRenderedTextMemo: @unchecked Sendable {
    public static let maxRows = 200
    /// Covers every context tab, so revisits never rebuild while memory stays
    /// bounded to a handful of small string matrices.
    static let maximumPages = 8

    private struct Key: Hashable {
        let pageID: GridRenderedPageID
        let generation: Int
        let plansSignature: String
    }

    private struct Entry: Sendable {
        let matrix: [[String]]
    }

    private let lock = NSLock()
    private var entries: [Key: Entry] = [:]
    private var recency: [Key] = []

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
        let key = Key(pageID: pageID, generation: generation, plansSignature: plansSignature)
        guard let entry = entries[key] else { return nil }
        touch(key)
        return entry.matrix
    }

    /// Stores one page matrix, evicting the least recently used page when
    /// over capacity. Pages larger than `maxRows` are refused and never
    /// disturb the pages already held.
    public func store(
        _ matrix: [[String]],
        pageID: GridRenderedPageID,
        generation: Int,
        plansSignature: String
    ) {
        lock.lock()
        defer { lock.unlock() }
        let key = Key(pageID: pageID, generation: generation, plansSignature: plansSignature)
        guard pageID.rowCount <= Self.maxRows, matrix.count <= Self.maxRows else {
            return
        }
        entries[key] = Entry(matrix: matrix)
        touch(key)
        while recency.count > Self.maximumPages {
            entries.removeValue(forKey: recency.removeLast())
        }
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

    /// Drops every held page. Kept for memory-pressure paths; navigation
    /// itself no longer clears because entries are keyed per page.
    public func clear() {
        lock.lock()
        defer { lock.unlock() }
        entries.removeAll()
        recency.removeAll()
    }

    var hasEntry: Bool {
        lock.lock()
        defer { lock.unlock() }
        return !entries.isEmpty
    }

    var entryRowCount: Int {
        lock.lock()
        defer { lock.unlock() }
        guard let key = recency.first, let entry = entries[key] else { return 0 }
        return entry.matrix.count
    }

    private func touch(_ key: Key) {
        recency.removeAll { $0 == key }
        recency.insert(key, at: 0)
    }
}
