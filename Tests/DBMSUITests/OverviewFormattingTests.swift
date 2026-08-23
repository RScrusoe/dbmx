import XCTest
@testable import DBMSUI
import DBMSFFI

final class OverviewFormattingTests: XCTestCase {
    // MARK: Bytes

    func testBytesRendersEmDashWhenUnreported() {
        XCTAssertEqual(OverviewFormatting.bytes(nil), "—")
    }

    func testBytesHumanizesZeroAndSmallCounts() {
        XCTAssertEqual(OverviewFormatting.bytes(0), "Zero kB")
        XCTAssertEqual(OverviewFormatting.bytes(512), "512 bytes")
    }

    func testBytesHumanizesKilobyteMegabyteAndGigabyteScales() {
        XCTAssertEqual(OverviewFormatting.bytes(1_024), "1 kB")
        XCTAssertEqual(OverviewFormatting.bytes(4_096), "4 kB")
        XCTAssertEqual(OverviewFormatting.bytes(1_048_576), "1 MB")
        XCTAssertEqual(OverviewFormatting.bytes(1_073_741_824), "1.07 GB")
        XCTAssertEqual(OverviewFormatting.bytes(1_099_511_627_776), "1.1 TB")
    }

    func testBytesAcceptsFullUnsignedRangeWithoutTrapping() {
        XCTAssertNotEqual(OverviewFormatting.bytes(UInt64.max), "—")
    }

    // MARK: Counts

    func testCountRendersEmDashWhenUnreported() {
        XCTAssertEqual(OverviewFormatting.count(nil), "—")
    }

    func testCountGroupsDigitsDeterministically() {
        XCTAssertEqual(OverviewFormatting.count(42), "42")
        XCTAssertEqual(OverviewFormatting.count(1_234_567), "1,234,567")
    }

    // MARK: Charset / collation

    func testCharacterSetCombinesBothParts() {
        XCTAssertEqual(
            OverviewFormatting.characterSet(collation: "utf8mb4_0900_ai_ci", charset: "utf8mb4"),
            "utf8mb4 / utf8mb4_0900_ai_ci"
        )
    }

    func testCharacterSetFallsBackToWhicheverPartIsReported() {
        XCTAssertEqual(OverviewFormatting.characterSet(collation: nil, charset: "latin1"), "latin1")
        XCTAssertEqual(
            OverviewFormatting.characterSet(collation: "utf8mb4_general_ci", charset: nil),
            "utf8mb4_general_ci"
        )
    }

    func testCharacterSetIsEmptyWhenNothingReported() {
        XCTAssertNil(OverviewFormatting.characterSet(collation: nil, charset: nil))
    }

    // MARK: Total size

    func testTotalSizeSumsDataAndIndexLengthWhenBothReported() {
        let stats = ExplorerTableStats(dataLength: 16_384, indexLength: 1_024)
        XCTAssertEqual(stats.totalSize, 17_408)
        XCTAssertEqual(OverviewFormatting.bytes(stats.totalSize), "17 kB")
    }

    func testTotalSizeRequiresBothComponents() {
        XCTAssertNil(ExplorerTableStats().totalSize)
        XCTAssertNil(ExplorerTableStats(dataLength: 100).totalSize)
        XCTAssertNil(ExplorerTableStats(indexLength: 100).totalSize)
    }
}
