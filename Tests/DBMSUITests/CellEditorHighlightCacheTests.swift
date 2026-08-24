@testable import DBMSUI
import Foundation
import XCTest

@MainActor
final class CellEditorHighlightCacheTests: XCTestCase {
    private func assertRangesMatchSupport(
        text: String,
        query: String,
        file: StaticString = #filePath,
        line: UInt = #line
    ) {
        var cache = CellFindHighlightCache()
        XCTAssertTrue(cache.needsRecompute(query: query, text: text), file: file, line: line)
        cache.store(query: query, text: text, ranges: CellEditorSupport.findMatchNSRanges(in: text, query: query))
        XCTAssertEqual(cache.matchRanges, CellEditorSupport.findMatchNSRanges(in: text, query: query), file: file, line: line)
        XCTAssertEqual(cache.matchRanges.count, CellEditorSupport.findMatchCount(in: text, query: query), file: file, line: line)
    }

    func testFreshCacheAlwaysNeedsRecompute() {
        let cache = CellFindHighlightCache()
        XCTAssertTrue(cache.needsRecompute(query: "abc", text: "abc abc"))
        XCTAssertTrue(cache.needsRecompute(query: "", text: ""))
    }

    func testSameInputsSkipRecomputeAndChangedInputsRecompute() {
        var cache = CellFindHighlightCache()
        cache.store(
            query: "ab",
            text: "ab ab",
            ranges: CellEditorSupport.findMatchNSRanges(in: "ab ab", query: "ab")
        )

        XCTAssertFalse(cache.needsRecompute(query: "ab", text: "ab ab"))

        XCTAssertTrue(cache.needsRecompute(query: "abc", text: "ab ab"))
        XCTAssertTrue(cache.needsRecompute(query: "", text: "ab ab"))
        XCTAssertTrue(cache.needsRecompute(query: "ab", text: "ab ab ab"))

        cache.store(query: "abc", text: "abc", ranges: [])
        XCTAssertFalse(cache.needsRecompute(query: "abc", text: "abc"))
        XCTAssertTrue(cache.needsRecompute(query: "ABC", text: "abc"))
    }

    func testMatchCountEquivalenceForTrickyQueries() {
        assertRangesMatchSupport(text: "aaaaaa", query: "aa")
        assertRangesMatchSupport(text: "aaa", query: "aaa")
        assertRangesMatchSupport(text: "AbC aBc ABC", query: "abc")
        assertRangesMatchSupport(text: "no matches here", query: "zzz")
        assertRangesMatchSupport(text: "anything", query: "")
        assertRangesMatchSupport(text: "", query: "x")
        assertRangesMatchSupport(text: "🌍a🌍b🌍", query: "🌍")
        assertRangesMatchSupport(text: "école ÉCOLE", query: "éco")
        assertRangesMatchSupport(text: String(repeating: "needle ", count: 500), query: "NEEDLE")
    }

    func testNavigationRangeSelectionMatchesLegacyScan() {
        var cache = CellFindHighlightCache()
        let text = "one two one three one"
        let ranges = CellEditorSupport.findMatchNSRanges(in: text, query: "one")
        cache.store(query: "one", text: text, ranges: ranges)

        XCTAssertEqual(cache.matchRanges.map(\.location), [0, 8, 18])

        let current = NSRange(location: 0, length: 3)
        let forward = cache.matchRanges.first(where: { $0.location > current.location }) ?? cache.matchRanges.first
        let backward = cache.matchRanges.last(where: { $0.location < current.location }) ?? cache.matchRanges.last
        XCTAssertEqual(forward?.location, 8)
        XCTAssertEqual(backward?.location, 18)

        let mid = NSRange(location: 8, length: 3)
        XCTAssertEqual(
            cache.matchRanges.last(where: { $0.location < mid.location })?.location,
            CellEditorSupport.findMatchNSRanges(in: text, query: "one").last(where: { $0.location < mid.location })?.location
        )
    }

    func testLargeTextRecomputeSkipsAreCheap() {
        var cache = CellFindHighlightCache()
        let largeText = String(repeating: "{\"k\":\"value with needle inside\"},\n", count: 20_000)
        let query = "needle"

        let ranges = CellEditorSupport.findMatchNSRanges(in: largeText, query: query)
        cache.store(query: query, text: largeText, ranges: ranges)

        measure {
            for _ in 0..<100 where cache.needsRecompute(query: query, text: largeText) {
                XCTFail("unchanged inputs must not request recompute")
            }
        }
    }
}
