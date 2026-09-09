@testable import DBMSUI
import AppKit
import XCTest

@MainActor
final class GridColumnWidthsTests: XCTestCase {
    func testWidthIsBoundedByMinimumAndMaximum() {
        XCTAssertEqual(
            GridColumnWidthEstimator.width(headerTextWidth: 1, sampleValueWidths: []),
            GridColumnWidthEstimator.minimumWidth
        )
        XCTAssertEqual(
            GridColumnWidthEstimator.width(headerTextWidth: 10_000, sampleValueWidths: []),
            GridColumnWidthEstimator.headerMaximumWidth
        )
        XCTAssertLessThanOrEqual(
            GridColumnWidthEstimator.width(headerTextWidth: 10, sampleValueWidths: [10_000]),
            GridColumnWidthEstimator.defaultMaximumWidth
        )
    }

    func testPercentileResistsOutliers() {
        let narrow = [CGFloat](repeating: 80, count: 19) + [2000]
        XCTAssertEqual(
            GridColumnWidthEstimator.width(headerTextWidth: 10, sampleValueWidths: narrow),
            80
        )
    }

    func testSamplingTakesHeadAndTail() {
        XCTAssertEqual(GridColumnWidthEstimator.sampleIndexes(rowCount: 3, sampleCount: 50), [0, 1, 2])
        XCTAssertEqual(
            GridColumnWidthEstimator.sampleIndexes(rowCount: 50, sampleCount: 10),
            [0, 1, 2, 3, 4, 45, 46, 47, 48, 49]
        )
    }

    func testCjkTextCountsDoubleWidth() {
        XCTAssertEqual(
            GridColumnWidthEstimator.estimateTextWidth("ab", charWidth: 8),
            GridColumnWidthEstimator.estimateTextWidth("あ", charWidth: 8)
        )
    }

    func testHeaderTitleCarriesNameAndTypeLines() {
        let title = GridHeaderTitles.attributedTitle(name: "time_created", type: "datetime(6)")
        XCTAssertEqual(title.string, "time_created\ndatetime(6)")
    }

    func testStoreRoundTripsWidthsAndEvictsOldest() {
        let store = GridColumnWidthStore()
        for index in 0..<GridColumnWidthStore.maximumEntries + 5 {
            store.save(key: "table-\(index)", widths: [0: 100 + CGFloat(index)], userSized: [0])
        }
        XCTAssertEqual(store.entryCount, GridColumnWidthStore.maximumEntries)
        XCTAssertNil(store.load(key: "table-0", count: 1))
        let latest = store.load(key: "table-\(GridColumnWidthStore.maximumEntries + 4)", count: 1)
        XCTAssertEqual(latest?.widths[0], 100 + CGFloat(GridColumnWidthStore.maximumEntries + 4))
        XCTAssertEqual(latest?.userSized, [0])
    }

    func testStoreRejectsMismatchedColumnCounts() {
        let store = GridColumnWidthStore()
        store.save(key: "orders", widths: [0: 120, 1: 140], userSized: [])
        XCTAssertNil(store.load(key: "orders", count: 3))
        XCTAssertNotNil(store.load(key: "orders", count: 2))
    }
}
