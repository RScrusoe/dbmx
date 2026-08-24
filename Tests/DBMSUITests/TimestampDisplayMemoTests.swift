@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// The display memo must be transparent: cached and uncached renders agree,
/// different modes/interpretations never collide, and explicit invalidation
/// cannot change any output.
final class TimestampDisplayMemoTests: XCTestCase {
    private let formatter = TimestampFormatter()
    private let kind = TimestampColumnKind.dateTime

    override func setUp() {
        super.setUp()
        TimestampFormatter.invalidateDisplayMemo()
    }

    func testRepeatedRendersAreStableAcrossCacheHitsAndInvalidation() {
        let raw = "2024-03-01 12:34:56"
        let first = formatter.render(rawValue: raw, columnKind: kind, interpretation: .utc, mode: .utc)
        let second = formatter.render(rawValue: raw, columnKind: kind, interpretation: .utc, mode: .utc)
        XCTAssertEqual(first, second)
        XCTAssertEqual(first, "2024-03-01T12:34:56Z")

        TimestampFormatter.invalidateDisplayMemo()
        let third = formatter.render(rawValue: raw, columnKind: kind, interpretation: .utc, mode: .utc)
        XCTAssertEqual(third, first)
    }

    func testSameRawUnderDifferentModesYieldsDifferentOutputs() {
        let raw = "2024-03-01 12:00:00"
        let utc = formatter.render(rawValue: raw, columnKind: kind, interpretation: .utc, mode: .utc)
        let relative = formatter.render(
            rawValue: raw,
            columnKind: kind,
            interpretation: .utc,
            mode: .relative,
            now: Date(timeIntervalSince1970: rawToInstant(raw) + 3_600)
        )
        XCTAssertNotEqual(utc, relative)

        TimestampFormatter.invalidateDisplayMemo()
        XCTAssertEqual(formatter.render(rawValue: raw, columnKind: kind, interpretation: .utc, mode: .utc), utc)
    }

    func testInterpretationFlipProducesDistinctRenderings() {
        let raw = "2024-06-15 08:30:00"
        let plainUTC = formatter.render(rawValue: raw, columnKind: kind, interpretation: .utc, mode: .utc)
        let shiftedZone = formatter.render(
            rawValue: raw,
            columnKind: kind,
            interpretation: TimestampFormatter.Interpretation(timeZoneIdentifier: "America/New_York", isUnixEpoch: false),
            mode: .utc
        )
        XCTAssertEqual(plainUTC, "2024-06-15T08:30:00Z")
        XCTAssertEqual(shiftedZone, "2024-06-15T12:30:00Z")

        let epochRaw = "1718446600"
        let nonEpoch = formatter.render(rawValue: epochRaw, columnKind: kind, interpretation: .utc, mode: .utc)
        let epoch = formatter.render(
            rawValue: epochRaw,
            columnKind: kind,
            interpretation: TimestampFormatter.Interpretation(isUnixEpoch: true),
            mode: .utc
        )
        XCTAssertEqual(nonEpoch, epochRaw)
        XCTAssertEqual(epoch, "2024-06-15T10:16:40Z")
    }

    func testUnparseableAndDateKindValuesStayRawWithoutPollutingMemo() {
        let zero = formatter.render(rawValue: "0000-00-00 00:00:00", columnKind: kind, interpretation: .utc, mode: .local)
        XCTAssertEqual(zero, "0000-00-00 00:00:00")
        let date = formatter.render(rawValue: "2024-01-02", columnKind: .date, interpretation: .utc, mode: .local)
        XCTAssertEqual(date, "2024-01-02")

        TimestampFormatter.invalidateDisplayMemo()
        XCTAssertEqual(formatter.render(rawValue: zero, columnKind: kind, interpretation: .utc, mode: .local), zero)
    }

    private func rawToInstant(_ raw: String) -> TimeInterval {
        var components = DateComponents()
        components.year = 2024
        components.month = 3
        components.day = 1
        components.hour = 12
        components.minute = 0
        components.second = 0
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "UTC")!
        return calendar.date(from: components)!.timeIntervalSince1970
    }
}
