import XCTest
@testable import DBMSUI

final class PaletteHighlightTests: XCTestCase {
    func testMoveWrapsInBothDirectionsAndRequestsScroll() {
        var highlight = PaletteHighlight()
        highlight.move(delta: 1, count: 3)
        XCTAssertEqual(highlight.index, 1)
        XCTAssertTrue(highlight.shouldScroll)

        highlight.move(delta: -1, count: 3)
        XCTAssertEqual(highlight.index, 0)

        highlight.move(delta: -1, count: 3)
        XCTAssertEqual(highlight.index, 2)
        XCTAssertTrue(highlight.shouldScroll)
    }

    func testMoveWithEmptyListIsANoOp() {
        var highlight = PaletteHighlight()
        highlight.move(delta: 1, count: 0)
        XCTAssertEqual(highlight.index, 0)
        XCTAssertFalse(highlight.shouldScroll)
    }

    func testHoverHighlightsWithoutRequestingScroll() {
        var highlight = PaletteHighlight()
        highlight.move(delta: 2, count: 5)
        XCTAssertTrue(highlight.shouldScroll)

        highlight.hover(index: 4, count: 5)
        XCTAssertEqual(highlight.index, 4)
        XCTAssertFalse(highlight.shouldScroll)
    }

    func testHoverRejectsOutOfRangeIndexes() {
        var highlight = PaletteHighlight()
        highlight.hover(index: 9, count: 3)
        XCTAssertEqual(highlight.index, 0)
        highlight.hover(index: -1, count: 3)
        XCTAssertEqual(highlight.index, 0)
    }

    func testClampKeepsHighlightValidAfterResultsShrink() {
        var highlight = PaletteHighlight()
        highlight.move(delta: 4, count: 5)
        XCTAssertEqual(highlight.index, 4)

        highlight.clamp(count: 2)
        XCTAssertEqual(highlight.index, 1)
        XCTAssertFalse(highlight.shouldScroll)

        highlight.clamp(count: 0)
        XCTAssertEqual(highlight.index, 0)
    }

    func testResetClearsIndexAndScrollRequest() {
        var highlight = PaletteHighlight()
        highlight.move(delta: 3, count: 5)
        highlight.reset()
        XCTAssertEqual(highlight, PaletteHighlight(index: 0))
    }

    func testConsumeScrollRequestClearsTheFlagOnly() {
        var highlight = PaletteHighlight()
        highlight.move(delta: 1, count: 4)
        highlight.consumeScrollRequest()
        XCTAssertEqual(highlight.index, 1)
        XCTAssertFalse(highlight.shouldScroll)
    }
}
