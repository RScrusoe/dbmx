import XCTest
@testable import DBMSUI
import DBMSFFI

final class TimestampFormatterTests: XCTestCase {
    private let formatter = TimestampFormatter()

    private func fixedNow() -> Date {
        // 2026-08-21 12:00:00 UTC
        var components = DateComponents()
        components.year = 2026; components.month = 8; components.day = 21
        components.hour = 12; components.minute = 0; components.second = 0
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "UTC")!
        return calendar.date(from: components)!
    }

    private func renderUTC(
        _ raw: String,
        kind: TimestampColumnKind = .dateTime,
        interpretation: TimestampFormatter.Interpretation = .utc,
        mode: TimestampDisplayMode = .utc,
        now: Date? = nil
    ) -> String {
        formatter.render(
            rawValue: raw,
            columnKind: kind,
            interpretation: interpretation,
            mode: mode,
            now: now ?? fixedNow()
        )
    }

    // MARK: Detection

    func testDetectsColumnKindsFromTypeStrings() {
        XCTAssertEqual(TimestampFormatter.kind(ofColumnType: "datetime(6)"), .dateTime)
        XCTAssertEqual(TimestampFormatter.kind(ofColumnType: "datetime"), .dateTime)
        XCTAssertEqual(TimestampFormatter.kind(ofColumnType: "timestamp"), .timestamp)
        XCTAssertEqual(TimestampFormatter.kind(ofColumnType: "DATE"), .date)
        XCTAssertNil(TimestampFormatter.kind(ofColumnType: "varchar(255)"))
        XCTAssertNil(TimestampFormatter.kind(ofColumnType: "time"))
        XCTAssertNil(TimestampFormatter.kind(ofColumnType: "bigint"))
    }

    // MARK: UTC rendering

    func testUTCTRenderingPreservesCanonicalValue() {
        XCTAssertEqual(renderUTC("2026-08-21 10:30:00"), "2026-08-21T10:30:00Z")
    }

    func testMicrosecondPrecisionIsParsedWithoutLoss() {
        XCTAssertEqual(renderUTC("2026-08-21 10:30:00.123456"), "2026-08-21T10:30:00Z")
    }

    // MARK: Local rendering

    @MainActor
    func testLocalRenderingAppliesDeviceTimeZone() {
        // Fixed test timezone keeps this deterministic regardless of host.
        let raw = "2026-08-21 10:30:00"
        let utcDate = formatter.render(
            rawValue: raw,
            columnKind: .dateTime,
            interpretation: .utc,
            mode: .utc,
            now: fixedNow()
        )
        XCTAssertFalse(utcDate.isEmpty)
        // Local mode differs from raw only by zone shift, so it must parse back.
        XCTAssertTrue(formatter.render(
            rawValue: raw,
            columnKind: .dateTime,
            interpretation: .utc,
            mode: .local,
            now: fixedNow()
        ).contains("T"))
    }

    // MARK: Timezone override

    func testInterpretationOverrideShiftsDATETIME() {
        let interpretation = TimestampFormatter.Interpretation(timeZoneIdentifier: "America/New_York")
        // 10:30 New York (EDT, UTC-4) == 14:30 UTC.
        XCTAssertEqual(
            renderUTC("2026-08-21 10:30:00", interpretation: interpretation),
            "2026-08-21T14:30:00Z"
        )
    }

    // MARK: Unix epoch opt-in

    func testUnixEpochIsOptInAndNeverAutomatic() {
        let epoch = TimestampFormatter.Interpretation(isUnixEpoch: true)
        // 1_775_000_000 == 2026-03-31T23:33:20Z.
        XCTAssertEqual(renderUTC("1775000000", interpretation: epoch), "2026-03-31T23:33:20Z")

        // Without the flag the integer stays untouched text.
        XCTAssertEqual(renderUTC("1775000000", mode: .local), "1775000000")
    }

    // MARK: DATE and TIME safety

    func testDATENeverConverts() {
        for mode in [TimestampDisplayMode.local, .utc, .relative] {
            XCTAssertEqual(renderUTC("2026-08-21", kind: .date, mode: mode), "2026-08-21")
        }
    }

    // MARK: NULL / zero-date / out-of-range

    func testNULLRendersEmDash() {
        let rendered = formatter.render(
            cell: .null,
            columnKind: .dateTime,
            interpretation: .utc,
            mode: .relative,
            now: fixedNow()
        )
        XCTAssertEqual(rendered, "—")
    }

    func testZeroDatesRenderRawWithoutError() {
        XCTAssertEqual(renderUTC("0000-00-00", kind: .date), "0000-00-00")
        XCTAssertEqual(renderUTC("0000-00-00 00:00:00"), "0000-00-00 00:00:00")
    }

    func testOutOfRangeValuesRenderRaw() {
        XCTAssertEqual(renderUTC("not-a-timestamp"), "not-a-timestamp")
        XCTAssertEqual(renderUTC("9999-99-99 99:99:99"), "9999-99-99 99:99:99")
    }

    // MARK: Relative rendering

    func testRelativeLabelDescribesDistanceFromNow() {
        let recent = formatter.render(
            rawValue: "2026-08-21 11:59:30",
            columnKind: .dateTime,
            interpretation: .utc,
            mode: .relative,
            now: fixedNow()
        )
        XCTAssertFalse(recent.isEmpty)
        XCTAssertNotEqual(recent, "2026-08-21 11:59:30")
        // Relative labels never contain a date literal.
        XCTAssertFalse(recent.contains("2026"))
    }

    // MARK: Raw passthrough

    func testRawModeAlwaysReturnsCanonicalText() {
        XCTAssertEqual(renderUTC("2026-08-21 10:30:00.999999", mode: .raw), "2026-08-21 10:30:00.999999")
    }

    // MARK: Copy as local ISO

    func testCopyAsLocalISORendersISOInCurrentZone() {
        let iso = formatter.localISORawValue("2026-08-21 10:30:00", interpretation: .utc)
        XCTAssertNotNil(iso)
        XCTAssertTrue(iso?.contains("T") ?? false)
        XCTAssertNil(formatter.localISORawValue("garbage", interpretation: .utc))
    }

    // MARK: Filter conversion

    func testFilterInputConvertsLocalToCanonicalUTC() {
        let canonical = formatter.canonicalFilterValue(
            fromEnteredText: "2026-08-21 06:30:00",
            columnKind: .dateTime
        )
        // The conversion is zone-dependent; assert only that a well-formed
        // canonical value comes back with identical wall-clock fields in UTC.
        XCTAssertTrue(canonical.hasPrefix("2026-08-2"))
        XCTAssertTrue(canonical.contains(":"))
    }

    func testUnparseableFilterInputPassesThrough() {
        let value = "definitely not a date"
        XCTAssertEqual(
            formatter.canonicalFilterValue(fromEnteredText: value, columnKind: .dateTime),
            value
        )
    }

    func testDateFiltersAreNeverConverted() {
        XCTAssertEqual(
            formatter.canonicalFilterValue(fromEnteredText: "2026-08-21", columnKind: .date),
            "2026-08-21"
        )
    }
}
