@testable import DBMSUI
import Foundation
import XCTest

/// Regression pins for the timestamp fast-path perf change (commit a47b836).
/// The byte-level UTC parser, the memo-first render order, and the time-zone
/// cache must all be behavior-transparent: these tests assert what the code
/// does today, not what a future optimization might do.
final class TimestampFastPathTests: XCTestCase {
    private let formatter = TimestampFormatter()
    private let utc = TimeZone(identifier: "UTC")!

    override func setUp() {
        super.setUp()
        TimestampFormatter.invalidateDisplayMemo()
    }

    // MARK: - Fast parser equivalence

    /// Inputs where the fast path and the calendar path must agree exactly,
    /// including agreement on nil. The public entry point must agree too.
    func testFastPathMatchesCalendarPathAcrossShapes() {
        let inputs = [
            "2024-01-15",
            "2024-01-15 10:20:30",
            "2024-02-29",
            "2024-02-29 23:59:59",
            "2023-02-29",
            "2023-02-29 10:20:30",
            "1583-01-01",
            "1583-01-01 00:00:00",
            "2023-13-01",
            "2024-01-00",
            "2024-01-32",
            "2023-02-30",
            "2024-01-15 24:00:00",
            "2024-01-15 24:00:01",
            "2024-01-15 10:60:30",
            "2024-01-15 10:20:60",
            "2024-01-15T10:20:30",
            " 2024-01-15",
            "2024-01-15 ",
            "",
            "2024-01-1",
            "2024-01-151",
            "２０２４-０１-１５",
            "1775000000",
            "1234567890",
        ]
        for input in inputs {
            let fast = TimestampFormatter.parseUTCFixedShape(input)
            let calendar = TimestampFormatter.parseCalendarDateTime(input, in: utc)
            assertSameInstant(fast, calendar, input)
            assertSameInstant(
                TimestampFormatter.parse(input, interpretation: .utc),
                calendar,
                input
            )
        }
    }

    /// Inputs the fast path deliberately declines (nil) so the calendar path
    /// keeps deciding: fractional seconds and pre-Gregorian years. The public
    /// entry point must return whatever the calendar path gives.
    func testFastPathFallsThroughToCalendarPath() {
        let fractional = "2024-01-15 10:20:30.123456"
        XCTAssertNil(TimestampFormatter.parseUTCFixedShape(fractional))
        let viaCalendar = TimestampFormatter.parseCalendarDateTime(fractional, in: utc)
        XCTAssertNotNil(viaCalendar)
        assertSameInstant(
            TimestampFormatter.parse(fractional, interpretation: .utc),
            viaCalendar,
            fractional
        )
        assertSameInstant(
            TimestampFormatter.parse(fractional, interpretation: .utc),
            TimestampFormatter.parse("2024-01-15 10:20:30", interpretation: .utc),
            fractional
        )

        for input in ["1582-12-31", "1582-12-31 23:59:59"] {
            XCTAssertNil(
                TimestampFormatter.parseUTCFixedShape(input),
                "fast path must decline pre-Gregorian \(input.debugDescription)"
            )
            assertSameInstant(
                TimestampFormatter.parse(input, interpretation: .utc),
                TimestampFormatter.parseCalendarDateTime(input, in: utc),
                input
            )
        }
    }

    // MARK: - Memo hit before parsing

    func testMemoizedRendersAreByteIdenticalAndSurviveInvalidation() {
        let raw = "2024-03-01 12:34:56"
        for mode in [TimestampDisplayMode.utc, .local] {
            let first = formatter.render(
                rawValue: raw,
                columnKind: .dateTime,
                interpretation: .utc,
                mode: mode
            )
            let second = formatter.render(
                rawValue: raw,
                columnKind: .dateTime,
                interpretation: .utc,
                mode: mode
            )
            XCTAssertEqual(first, second, "memo hit must return byte-identical output for \(mode)")

            TimestampFormatter.invalidateDisplayMemo()
            let third = formatter.render(
                rawValue: raw,
                columnKind: .dateTime,
                interpretation: .utc,
                mode: mode
            )
            XCTAssertEqual(third, first, "post-invalidation render must equal the memoized value for \(mode)")
        }
    }

    func testRelativeModeBypassesMemoAndRawPassesThrough() {
        let raw = "2024-03-01 12:00:00"
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = utc
        let instant = calendar.date(
            from: DateComponents(year: 2024, month: 3, day: 1, hour: 12)
        )!
        let near = instant.addingTimeInterval(90)
        let far = instant.addingTimeInterval(400 * 86_400)

        func relative(now: Date) -> String {
            formatter.render(
                rawValue: raw,
                columnKind: .dateTime,
                interpretation: .utc,
                mode: .relative,
                now: now
            )
        }

        let nearLabel = relative(now: near)
        let farLabel = relative(now: far)
        XCTAssertNotEqual(nearLabel, farLabel, "relative labels must depend on now, never the memo")
        XCTAssertEqual(relative(now: near), nearLabel, "repeating now must reproduce the label exactly")

        XCTAssertEqual(
            formatter.render(rawValue: raw, columnKind: .dateTime, interpretation: .utc, mode: .raw),
            raw
        )
        XCTAssertEqual(
            formatter.render(rawValue: "not-a-date", columnKind: .dateTime, interpretation: .utc, mode: .raw),
            "not-a-date"
        )
    }

    // MARK: - Non-UTC time-zone cache

    func testTimeZoneCacheResolvesEachIdentifierCorrectly() {
        let identifiers = ["UTC", "America/New_York", "Asia/Kolkata", "Australia/Lord_Howe", "Pacific/Chatham"]
        let raws = ["2024-01-15 10:20:30", "2024-07-15 10:20:30"]
        for id in identifiers {
            assertZoneRendersMatchFreshZone(identifier: id, raws: raws, repeats: 3)
        }

        let raw = "2024-01-15 10:20:30"
        let fallback = formatter.render(
            rawValue: raw,
            columnKind: .dateTime,
            interpretation: TimestampFormatter.Interpretation(timeZoneIdentifier: "Not/AZone"),
            mode: .utc
        )
        let plainUTC = formatter.render(
            rawValue: raw,
            columnKind: .dateTime,
            interpretation: .utc,
            mode: .utc
        )
        XCTAssertEqual(fallback, plainUTC, "invalid identifier must fall back to UTC")
        XCTAssertEqual(fallback, "2024-01-15T10:20:30Z")

        for zone in TimeZone.knownTimeZoneIdentifiers.prefix(40) {
            _ = formatter.render(
                rawValue: raw,
                columnKind: .dateTime,
                interpretation: TimestampFormatter.Interpretation(timeZoneIdentifier: zone),
                mode: .utc
            )
        }
        for id in identifiers {
            assertZoneRendersMatchFreshZone(identifier: id, raws: raws, repeats: 3)
        }
    }

    // MARK: - Helpers

    private func assertZoneRendersMatchFreshZone(identifier id: String, raws: [String], repeats: Int) {
        guard let freshZone = TimeZone(identifier: id) else {
            XCTFail("expected \(id) to resolve")
            return
        }
        let interpretation = TimestampFormatter.Interpretation(timeZoneIdentifier: id)
        for raw in raws {
            var rendered: String?
            for _ in 0..<repeats {
                rendered = formatter.render(
                    rawValue: raw,
                    columnKind: .dateTime,
                    interpretation: interpretation,
                    mode: .utc
                )
            }
            XCTAssertEqual(
                rendered,
                expectedUTCISO(rawWallTime: raw, in: freshZone),
                "cached zone \(id) must match a freshly constructed zone for \(raw.debugDescription)"
            )
        }
    }

    /// Builds the expected UTC ISO string without touching the formatter's
    /// memoized zone resolver: wall-clock components read in a freshly
    /// constructed zone, rendered with the same ISO options the formatter uses.
    private func expectedUTCISO(rawWallTime raw: String, in zone: TimeZone) -> String {
        let wallParts = raw.split(separator: " ")
        let dateParts = wallParts[0].split(separator: "-").compactMap { Int($0) }
        let timeParts = wallParts[1].split(separator: ":").compactMap { Int($0) }
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone
        let instant = calendar.date(
            from: DateComponents(
                year: dateParts[0],
                month: dateParts[1],
                day: dateParts[2],
                hour: timeParts[0],
                minute: timeParts[1],
                second: timeParts[2]
            )
        )!
        let iso = ISO8601DateFormatter()
        iso.formatOptions = [.withInternetDateTime]
        iso.timeZone = TimeZone(identifier: "UTC")
        return iso.string(from: instant)
    }

    private func assertSameInstant(
        _ first: Date?,
        _ second: Date?,
        _ input: String,
        file: StaticString = #filePath,
        line: UInt = #line
    ) {
        XCTAssertEqual(
            first?.timeIntervalSince1970,
            second?.timeIntervalSince1970,
            "instant mismatch for \(input.debugDescription)",
            file: file,
            line: line
        )
    }
}
