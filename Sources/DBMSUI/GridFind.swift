import DBMSFFI
import Foundation

/// One case-insensitive find hit in page coordinates. The grid find bar is a
/// view-only lens over the loaded page: it never issues a query and never
/// mutates browse state, filters, or the retained snapshot.
public struct GridFindMatch: Equatable, Sendable {
    /// Source row index in the loaded page.
    public let row: Int
    /// Column index in the loaded page.
    public let column: Int

    public init(row: Int, column: Int) {
        self.row = row
        self.column = column
    }
}

public enum GridFind {
    /// Row-major matches of a trimmed, non-empty query across the displayed
    /// cell texts. A blank query matches nothing so the full page stays put.
    public static func matches(displayTexts: [[String]], query: String) -> [GridFindMatch] {
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !needle.isEmpty else { return [] }
        var hits: [GridFindMatch] = []
        for (row, texts) in displayTexts.enumerated() {
            for (column, text) in texts.enumerated() {
                if !CellEditorSupport.findMatchRanges(in: text, query: needle).isEmpty {
                    hits.append(GridFindMatch(row: row, column: column))
                }
            }
        }
        return hits
    }

    /// Source row indexes containing at least one match, in page order. The
    /// grid renders exactly these rows while the find bar is filtering.
    public static func visibleSourceIndices(matches: [GridFindMatch]) -> [Int] {
        var seen = Set<Int>()
        return matches.compactMap { match in
            seen.insert(match.row).inserted ? match.row : nil
        }
    }

    /// Maps SwiftUI-owned source selection into grid-visible indexes. Stale
    /// source rows outside the filtered set are dropped, never clamped onto
    /// a different row.
    public static func visibleSelection(from sourceSelection: IndexSet, sourceIndices: [Int]) -> IndexSet {
        var visible = IndexSet()
        for (visibleIndex, sourceIndex) in sourceIndices.enumerated() where sourceSelection.contains(sourceIndex) {
            visible.insert(visibleIndex)
        }
        return visible
    }

    /// Maps grid-visible selection back into source coordinates for the row
    /// detail panel, copy paths, and export menus.
    public static func sourceSelection(from visibleSelection: IndexSet, sourceIndices: [Int]) -> IndexSet {
        var source = IndexSet()
        for visibleIndex in visibleSelection where sourceIndices.indices.contains(visibleIndex) {
            source.insert(sourceIndices[visibleIndex])
        }
        return source
    }

    /// Pill counter text: the 1-based position of the current match, the
    /// total, or the empty/no-match states.
    public static func countText(current: Int, total: Int, query: String) -> String {
        guard !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return "" }
        guard total > 0 else { return "No matches" }
        return "\(min(current, total - 1) + 1) of \(total)"
    }

    /// Next match with wraparound, mirroring the inspector find behavior.
    public static func nextIndex(after current: Int, count: Int) -> Int {
        guard count > 0 else { return 0 }
        return (current + 1) % count
    }

    /// Previous match with wraparound.
    public static func previousIndex(before current: Int, count: Int) -> Int {
        guard count > 0 else { return 0 }
        return (current + count - 1) % count
    }
}
