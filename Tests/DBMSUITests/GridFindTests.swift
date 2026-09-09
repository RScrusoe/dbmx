@testable import DBMSUI
import XCTest

final class GridFindTests: XCTestCase {
    private let texts = [
        ["Apple", "red"],
        ["banana", "Yellow"],
        ["CHERRY", "red delicious"],
    ]

    func testBlankQueryMatchesNothing() {
        XCTAssertTrue(GridFind.matches(displayTexts: texts, query: "").isEmpty)
        XCTAssertTrue(GridFind.matches(displayTexts: texts, query: "   ").isEmpty)
        XCTAssertTrue(GridFind.matches(displayTexts: [], query: "a").isEmpty)
    }

    func testMatchingIsCaseInsensitiveAndRowMajor() {
        XCTAssertEqual(
            GridFind.matches(displayTexts: texts, query: "red"),
            [GridFindMatch(row: 0, column: 1), GridFindMatch(row: 2, column: 1)]
        )
        XCTAssertEqual(
            GridFind.matches(displayTexts: texts, query: "AN"),
            [GridFindMatch(row: 1, column: 0)]
        )
    }

    func testQueryIsTrimmedBeforeMatching() {
        XCTAssertEqual(
            GridFind.matches(displayTexts: texts, query: "  cherry  "),
            [GridFindMatch(row: 2, column: 0)]
        )
    }

    func testVisibleSourceIndicesDeduplicateRowsInPageOrder() {
        let matches = [
            GridFindMatch(row: 2, column: 1),
            GridFindMatch(row: 0, column: 0),
            GridFindMatch(row: 2, column: 0),
        ]
        XCTAssertEqual(GridFind.visibleSourceIndices(matches: matches), [2, 0])
    }

    func testSelectionMappingDropsStaleRowsInsteadOfClamping() {
        let sourceIndices = [3, 5, 7]
        XCTAssertEqual(
            GridFind.visibleSelection(from: IndexSet([5, 6]), sourceIndices: sourceIndices),
            IndexSet(integer: 1)
        )
        XCTAssertEqual(
            GridFind.sourceSelection(from: IndexSet([0, 2, 9]), sourceIndices: sourceIndices),
            IndexSet([3, 7])
        )
        XCTAssertTrue(GridFind.visibleSelection(from: IndexSet(), sourceIndices: sourceIndices).isEmpty)
    }

    func testCountText() {
        XCTAssertEqual(GridFind.countText(current: 0, total: 0, query: ""), "")
        XCTAssertEqual(GridFind.countText(current: 0, total: 0, query: "x"), "No matches")
        XCTAssertEqual(GridFind.countText(current: 0, total: 9, query: "x"), "1 of 9")
        XCTAssertEqual(GridFind.countText(current: 8, total: 9, query: "x"), "9 of 9")
        XCTAssertEqual(GridFind.countText(current: 40, total: 9, query: "x"), "9 of 9")
    }

    func testNavigationWrapsAtBothEnds() {
        XCTAssertEqual(GridFind.nextIndex(after: 0, count: 3), 1)
        XCTAssertEqual(GridFind.nextIndex(after: 2, count: 3), 0)
        XCTAssertEqual(GridFind.previousIndex(before: 0, count: 3), 2)
        XCTAssertEqual(GridFind.previousIndex(before: 1, count: 3), 0)
        XCTAssertEqual(GridFind.nextIndex(after: 0, count: 0), 0)
        XCTAssertEqual(GridFind.previousIndex(before: 0, count: 0), 0)
    }
}
