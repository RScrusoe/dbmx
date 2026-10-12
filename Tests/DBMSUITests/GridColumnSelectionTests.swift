@testable import DBMSUI
import AppKit
import XCTest

final class GridColumnSelectionTests: XCTestCase {
    func testReplaceSelectsOnlyThatColumnAndAnchorsThere() {
        let selection = GridColumnSelection()
            .applying(.toggle, to: 0)
            .applying(.toggle, to: 2)
            .applying(.replace, to: 4)

        XCTAssertEqual(selection.indexes, IndexSet(integer: 4))
        XCTAssertEqual(selection.anchor, 4)
    }

    func testToggleAddsAndRemovesWithoutDisturbingOtherColumns() {
        let added = GridColumnSelection()
            .applying(.toggle, to: 1)
            .applying(.toggle, to: 3)
        XCTAssertEqual(added.indexes, IndexSet([1, 3]))

        let removed = added.applying(.toggle, to: 1)
        XCTAssertEqual(removed.indexes, IndexSet(integer: 3))
    }

    func testExtendSelectsInclusiveRangeFromAnchorInEitherDirection() {
        let forward = GridColumnSelection()
            .applying(.toggle, to: 2)
            .applying(.extend, to: 5)
        XCTAssertEqual(forward.indexes, IndexSet(2...5))

        let backward = GridColumnSelection()
            .applying(.toggle, to: 5)
            .applying(.extend, to: 2)
        XCTAssertEqual(backward.indexes, IndexSet(2...5))
    }

    /// The origin stays fixed, so widening then narrowing re-ranges from the
    /// same column instead of drifting with each click.
    func testRepeatedExtendRangesFromTheSameAnchor() {
        let reranged = GridColumnSelection()
            .applying(.toggle, to: 2)
            .applying(.extend, to: 5)
            .applying(.extend, to: 0)

        XCTAssertEqual(reranged.indexes, IndexSet(0...2))
        XCTAssertEqual(reranged.anchor, 2)
    }

    func testExtendWithoutAnchorSelectsOnlyTheClickedColumn() {
        let selection = GridColumnSelection().applying(.extend, to: 3)

        XCTAssertEqual(selection.indexes, IndexSet(integer: 3))
        XCTAssertEqual(selection.anchor, 3)
    }

    /// Nil is the "every column" contract the exporter and clipboard rely on.
    /// Changing it would silently narrow every export that has no picks.
    func testEmptySelectionExportsEveryColumn() {
        XCTAssertTrue(GridColumnSelection().isEmpty)
        XCTAssertNil(GridColumnSelection().exportColumnIndexes)

        let toggledOff = GridColumnSelection()
            .applying(.toggle, to: 1)
            .applying(.toggle, to: 1)
        XCTAssertNil(toggledOff.exportColumnIndexes)
    }

    func testNonEmptySelectionExportsOnlyThePickedColumns() {
        let selection = GridColumnSelection()
            .applying(.toggle, to: 0)
            .applying(.toggle, to: 2)

        XCTAssertFalse(selection.isEmpty)
        XCTAssertEqual(selection.exportColumnIndexes, IndexSet([0, 2]))
    }

    func testCommandAndShiftClicksSelectAndPlainClicksKeepTheSortMenu() {
        XCTAssertEqual(GridColumnSelection.gesture(for: .command), .toggle)
        XCTAssertEqual(GridColumnSelection.gesture(for: .shift), .extend)
        XCTAssertEqual(GridColumnSelection.gesture(for: [.command, .shift]), .toggle)
        XCTAssertNil(GridColumnSelection.gesture(for: []))
        XCTAssertNil(GridColumnSelection.gesture(for: .option))
    }
}
