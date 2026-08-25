@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// The formatter's shared caches (display memo, calendars, ISO formatters,
/// relative formatter) are consulted from every rendered cell. Concurrent
/// rendering must produce byte-identical output to single-threaded rendering.
final class TimestampFormatterConcurrencyTests: XCTestCase {
    override func setUp() {
        super.setUp()
        TimestampFormatter.invalidateDisplayMemo()
    }

    func testConcurrentRendersAcrossModesAndInterpretationsMatchSequentialReference() {
        let raws = [
            "2024-03-01 12:34:56",
            "2024-06-15 08:30:00.123456",
            "1999-12-31 23:59:59",
            "0000-00-00 00:00:00",
            "1718446600",
            "not-a-date",
        ]
        let interpretations = [
            TimestampFormatter.Interpretation.utc,
            TimestampFormatter.Interpretation(timeZoneIdentifier: "America/New_York"),
            TimestampFormatter.Interpretation(timeZoneIdentifier: "Asia/Kolkata"),
            TimestampFormatter.Interpretation(isUnixEpoch: true),
        ]
        let modes: [TimestampDisplayMode] = [.raw, .utc, .local]
        let reference = Self.renders(raws, interpretations, modes)

        DispatchQueue.concurrentPerform(iterations: 64) { _ in
            XCTAssertEqual(Self.renders(raws, interpretations, modes), reference)
        }
    }

    func testConcurrentCalendarCacheEvictionParsesConsistently() {
        let zones = TimeZone.knownTimeZoneIdentifiers
        let raw = "2024-06-15 08:30:00"
        let reference = zones.map { zone -> String in
            Self.render(raw, zone: zone)
        }

        // More distinct zones than the 32-entry cache forces inserts and
        // evictions to interleave across threads.
        DispatchQueue.concurrentPerform(iterations: zones.count) { index in
            XCTAssertEqual(Self.render(raw, zone: zones[index]), reference[index])
        }
    }

    func testConcurrentRelativeRendersAreDeterministic() {
        let raws = ["2024-03-01 12:34:56", "2020-01-01 00:00:00", "1718446600"]
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        let interpretation = TimestampFormatter.Interpretation.utc
        let reference = raws.map {
            Self.render($0, interpretation: interpretation, mode: .relative, now: now)
        }

        DispatchQueue.concurrentPerform(iterations: 64) { iteration in
            let index = iteration % raws.count
            XCTAssertEqual(
                Self.render(raws[index], interpretation: interpretation, mode: .relative, now: now),
                reference[index]
            )
        }
    }

    func testInvalidationDuringConcurrentRenderingKeepsOutputsStable() {
        let raws = ["2024-03-01 12:34:56", "2024-06-15 08:30:00"]
        let interpretations = [TimestampFormatter.Interpretation.utc]
        let modes: [TimestampDisplayMode] = [.utc, .local]
        let reference = Self.renders(raws, interpretations, modes)

        DispatchQueue.concurrentPerform(iterations: 32) { iteration in
            if iteration.isMultiple(of: 8) {
                TimestampFormatter.invalidateDisplayMemo()
            }
            XCTAssertEqual(Self.renders(raws, interpretations, modes), reference)
        }
    }

    private static func render(
        _ rawValue: String,
        interpretation: TimestampFormatter.Interpretation = .utc,
        mode: TimestampDisplayMode,
        now: Date = .now
    ) -> String {
        TimestampFormatter().render(
            rawValue: rawValue,
            columnKind: .dateTime,
            interpretation: interpretation,
            mode: mode,
            now: now
        )
    }

    private static func render(_ rawValue: String, zone: String) -> String {
        render(
            rawValue,
            interpretation: TimestampFormatter.Interpretation(timeZoneIdentifier: zone),
            mode: .local
        )
    }

    private static func renders(
        _ raws: [String],
        _ interpretations: [TimestampFormatter.Interpretation],
        _ modes: [TimestampDisplayMode]
    ) -> [String] {
        var outputs: [String] = []
        for raw in raws {
            for interpretation in interpretations {
                for mode in modes {
                    outputs.append(render(raw, interpretation: interpretation, mode: mode))
                }
            }
        }
        return outputs
    }
}
