import DBMSFFI
import Foundation
import os

/// How a datetime column's raw canonical value is rendered.
public enum TimestampDisplayMode: String, CaseIterable, Sendable, Equatable, Identifiable {
    case raw
    case local
    case utc
    case relative

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .raw: "Raw"
        case .local: "Local"
        case .utc: "UTC"
        case .relative: "Relative"
        }
    }
}

/// Pure formatting of DATETIME/TIMESTAMP/DATE values. The raw canonical value
/// stays the single source of truth for copy/export/edit/filter; this service
/// only renders presentation text.
public struct TimestampFormatter: Sendable {
    /// How a datetime column should be *interpreted* before rendering.
    public struct Interpretation: Sendable, Equatable, Hashable {
        /// IANA identifier applied to DATETIME values whose storage convention
        /// is not UTC (e.g. "America/New_York"). Nil means UTC.
        public var timeZoneIdentifier: String?
        /// Opt-in per-column reading of integer values as Unix epoch seconds.
        public var isUnixEpoch: Bool

        public static let utc = Interpretation(timeZoneIdentifier: nil, isUnixEpoch: false)

        public init(timeZoneIdentifier: String? = nil, isUnixEpoch: Bool = false) {
            self.timeZoneIdentifier = timeZoneIdentifier
            self.isUnixEpoch = isUnixEpoch
        }
    }

    public init() {}

    // MARK: Column detection

    /// Detects timestamp-bearing columns from MySQL `information_schema` type
    /// strings. TIME deliberately returns nil: it is a duration, not a point
    /// in time, and must never be timezone-converted.
    public static func kind(ofColumnType type: String) -> TimestampColumnKind? {
        let normalized = type.lowercased().trimmingCharacters(in: .whitespaces)
        if normalized.hasPrefix("datetime") { return .dateTime }
        if normalized.hasPrefix("timestamp") { return .timestamp }
        if normalized.hasPrefix("date") { return .date }
        return nil
    }

    // MARK: Rendering

    /// Renders one cell for display. Returns the em-dash for NULL and the raw
    /// string unchanged for zero-dates, out-of-range values, or anything that
    /// fails to parse — display must never error.
    public func render(
        cell: ExplorerTableCell,
        columnKind: TimestampColumnKind?,
        interpretation: Interpretation,
        mode: TimestampDisplayMode,
        now: Date = .now
    ) -> String {
        guard let columnKind else { return cell.displayText }
        switch cell {
        case .null:
            return "—"
        case let .dateTime(raw), let .date(raw):
            return render(
                rawValue: raw,
                columnKind: columnKind,
                interpretation: interpretation,
                mode: mode,
                now: now
            )
        default:
            return cell.displayText
        }
    }

    public func render(
        rawValue: String,
        columnKind: TimestampColumnKind,
        interpretation: Interpretation,
        mode: TimestampDisplayMode,
        now: Date = .now
    ) -> String {
        guard mode != .raw else { return rawValue }
        if columnKind == .date { return rawValue }

        // Memo hits skip parsing entirely; parsing dominates the cost of a
        // cold render and is a pure function of the same key.
        if mode == .utc || mode == .local {
            let key = DisplayMemoKey(rawValue: rawValue, kind: columnKind, interpretation: interpretation, mode: mode)
            if let hit = Self.memoizedDisplay(forKey: key) { return hit }
        }

        guard let instant = Self.parse(rawValue, interpretation: interpretation) else {
            return rawValue
        }

        switch mode {
        case .raw:
            return rawValue
        case .utc:
            return Self.storeDisplay(
                Self.isoString(from: instant, timeZone: Self.utcTimeZone),
                forKey: Self.DisplayMemoKey(rawValue: rawValue, kind: columnKind, interpretation: interpretation, mode: mode)
            )
        case .local:
            return Self.storeDisplay(
                Self.isoString(from: instant, timeZone: .current),
                forKey: Self.DisplayMemoKey(rawValue: rawValue, kind: columnKind, interpretation: interpretation, mode: mode)
            )
        case .relative:
            // Relative labels depend on `now`, so they stay uncached.
            return Self.relativeLabel(from: instant, to: now)
        }
    }

    /// Local ISO rendering used by the "Copy as local ISO" context action.
    public func localISORawValue(_ rawValue: String, interpretation: Interpretation) -> String? {
        guard let instant = Self.parse(rawValue, interpretation: interpretation) else { return nil }
        return Self.isoString(from: instant, timeZone: .current)
    }

    /// Canonical UTC value produced from user-entered filter input. Local
    /// input converts; input already carrying an explicit zone or offset, or
    /// unparseable text, passes through unchanged.
    public func canonicalFilterValue(
        fromEnteredText entered: String,
        columnKind: TimestampColumnKind
    ) -> String {
        let trimmed = entered.trimmingCharacters(in: .whitespaces)
        guard columnKind != .date, !trimmed.isEmpty else { return entered }
        guard let instant = Self.parseEntered(trimmed, assuming: .current) else { return entered }
        return Self.canonicalString(from: instant)
    }

    // MARK: Parsing

    private struct DisplayMemoKey: Hashable {
        let rawValue: String
        let kind: TimestampColumnKind
        let interpretation: Interpretation
        let mode: TimestampDisplayMode
    }

    private struct DisplayMemoState {
        var entries: [DisplayMemoKey: (generation: Int, value: String)] = [:]
        var generation = 0
    }

    private static let displayMemo = OSAllocatedUnfairLock(initialState: DisplayMemoState())
    private static let displayMemoCapacity = 1024

    /// UTC/local renderings are pure functions of the memo key, so a mode or
    /// interpretation flip naturally misses. The generation exists for explicit
    /// invalidation (e.g. tests); entries stamped with an older generation are
    /// treated as absent.
    public static func invalidateDisplayMemo() {
        displayMemo.withLock { state in
            state.entries.removeAll()
            state.generation &+= 1
        }
    }

    private static func memoizedDisplay(forKey key: DisplayMemoKey) -> String? {
        displayMemo.withLock { state -> String? in
            guard let entry = state.entries[key], entry.generation == state.generation else {
                return nil
            }
            return entry.value
        }
    }

    private static func storeDisplay(_ value: String, forKey key: DisplayMemoKey) -> String {
        displayMemo.withLock { state in
            if state.entries.count >= displayMemoCapacity {
                state.entries.removeAll()
            }
            state.entries[key] = (state.generation, value)
        }
        return value
    }

    private static let utcTimeZone = TimeZone(identifier: "UTC")!

    private static let timeZoneByIdentifier = OSAllocatedUnfairLock<[String: TimeZone]>(initialState: [:])

    /// `TimeZone(identifier:)` is costly and was resolved once per rendered
    /// cell; identifiers are few, so resolved zones are memoized.
    private static func timeZone(identifier: String) -> TimeZone? {
        timeZoneByIdentifier.withLock { cache in
            if let cached = cache[identifier] { return cached }
            guard let created = TimeZone(identifier: identifier) else { return nil }
            if cache.count >= 32 { cache.removeAll() }
            cache[identifier] = created
            return created
        }
    }

    private static let dateTimePattern = try! NSRegularExpression(
        pattern: "^([0-9]{4})-([0-9]{2})-([0-9]{2})(?: ([0-9]{2}):([0-9]{2}):([0-9]{2})(\\.[0-9]+)?)?$"
    )

    private static let calendarCache = OSAllocatedUnfairLock<[TimeZone: Calendar]>(initialState: [:])

    /// Calendars are expensive to construct and this type parses one value per
    /// rendered datetime cell, so instances are memoized per time zone.
    private static func gregorian(in timeZone: TimeZone) -> Calendar {
        calendarCache.withLock { cache in
            if let cached = cache[timeZone] { return cached }
            var calendar = Calendar(identifier: .gregorian)
            calendar.timeZone = timeZone
            if cache.count >= 32 {
                cache.removeAll()
            }
            cache[timeZone] = calendar
            return calendar
        }
    }

    /// Zero-dates ("0000-00-00", "0000-00-00 00:00:00") are invalid in modern
    /// MySQL but can still exist in old data; they fail parsing and render raw.
    static func parse(_ rawValue: String, interpretation: Interpretation) -> Date? {
        if interpretation.isUnixEpoch {
            return parseUnixEpoch(rawValue)
        }
        let sourceTimeZone = interpretation.timeZoneIdentifier
            .flatMap(timeZone(identifier:)) ?? utcTimeZone
        if sourceTimeZone == utcTimeZone, let fast = parseUTCFixedShape(rawValue) {
            return fast
        }
        return parseCalendarDateTime(rawValue, in: sourceTimeZone)
    }

    private static func parseUnixEpoch(_ rawValue: String) -> Date? {
        guard let seconds = Double(rawValue.trimmingCharacters(in: .whitespaces)), seconds.isFinite else {
            return nil
        }
        // Plausibility bound: values far outside 1970–2286 are almost never
        // epochs and would produce absurd labels.
        guard seconds > -62_167_219_200, seconds < 9_999_999_999 else { return nil }
        return Date(timeIntervalSince1970: seconds)
    }

    /// Allocation-free parse for the two dominant MySQL shapes,
    /// "YYYY-MM-DD" and "YYYY-MM-DD HH:MM:SS", read in UTC. Returns nil for
    /// anything else (fractions, odd shapes, pre-Gregorian years, invalid
    /// fields) so the calendar path keeps deciding those; where it answers,
    /// it matches that path exactly.
    static func parseUTCFixedShape(_ value: String) -> Date? {
        var value = value
        return value.withUTF8 { bytes -> Date? in
            guard bytes.count == 10 || bytes.count == 19 else { return nil }
            func digits(_ start: Int, _ count: Int) -> Int? {
                var result = 0
                for offset in start..<(start + count) {
                    let byte = bytes[offset]
                    guard byte >= 0x30, byte <= 0x39 else { return nil }
                    result = result * 10 + Int(byte - 0x30)
                }
                return result
            }
            guard bytes[4] == 0x2D, bytes[7] == 0x2D,
                  let year = digits(0, 4), let month = digits(5, 2), let day = digits(8, 2)
            else { return nil }
            var hour = 0, minute = 0, second = 0
            if bytes.count == 19 {
                guard bytes[10] == 0x20, bytes[13] == 0x3A, bytes[16] == 0x3A,
                      let parsedHour = digits(11, 2), let parsedMinute = digits(14, 2), let parsedSecond = digits(17, 2)
                else { return nil }
                hour = parsedHour
                minute = parsedMinute
                second = parsedSecond
            }
            guard year >= 1583, month >= 1, month <= 12, day >= 1,
                  hour <= 23, minute <= 59, second <= 59
            else { return nil }
            let isLeap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
            let monthLengths = [31, isLeap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
            guard day <= monthLengths[month - 1] else { return nil }
            // Days-from-civil (proleptic Gregorian), epoch 1970-01-01.
            let shiftedYear = month <= 2 ? year - 1 : year
            let era = shiftedYear / 400
            let yearOfEra = shiftedYear - era * 400
            let shiftedMonth = month > 2 ? month - 3 : month + 9
            let dayOfYear = (153 * shiftedMonth + 2) / 5 + day - 1
            let dayOfEra = yearOfEra * 365 + yearOfEra / 4 - yearOfEra / 100 + dayOfYear
            let days = era * 146_097 + dayOfEra - 719_468
            let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second
            return Date(timeIntervalSince1970: TimeInterval(seconds))
        }
    }

    static func parseCalendarDateTime(_ value: String, in timeZone: TimeZone) -> Date? {
        // "YYYY-MM-DD[ HH:MM:SS[.ffffff]]" — MySQL canonical shapes.
        let regex = dateTimePattern
        guard let match = regex.firstMatch(in: value, range: NSRange(value.startIndex..., in: value))
        else { return nil }

        func group(_ index: Int) -> String? {
            guard let range = Range(match.range(at: index), in: value) else { return nil }
            return String(value[range])
        }
        guard
            let year = Int(group(1) ?? ""),
            let month = Int(group(2) ?? ""),
            let day = Int(group(3) ?? "")
        else { return nil }
        let hour = Int(group(4) ?? "") ?? 0
        let minute = Int(group(5) ?? "") ?? 0
        let second = Int(group(6) ?? "") ?? 0
        let fractional = group(7).map { "0\($0)" } ?? "0"
        let micros = min(Int(Double(fractional) ?? 0 * 1_000_000), 999_999)

        // MySQL zero-dates ("0000-00-00") and impossible fields must fail
        // parsing so they render raw instead of rolling over silently.
        guard month >= 1, month <= 12, day >= 1, day <= 31,
              hour <= 23, minute <= 59, second <= 59
        else { return nil }

        var components = DateComponents()
        components.year = year
        components.month = month
        components.day = day
        components.hour = hour
        components.minute = minute
        components.second = second
        let calendar = gregorian(in: timeZone)
        guard let date = calendar.date(from: components) else { return nil }
        // Reject rollover: e.g. Feb 30 must not become March 2.
        let verified = calendar.dateComponents([.year, .month, .day], from: date)
        guard verified.year == year, verified.month == month, verified.day == day else { return nil }
        return date.addingTimeInterval(Double(micros) / 1_000_000)
    }

    private static func parseEntered(_ value: String, assuming timeZone: TimeZone) -> Date? {
        let trimmed = value.hasSuffix("Z") ? String(value.dropLast()) : value
        let normalized = trimmed.replacingOccurrences(of: "T", with: " ")
        return parseCalendarDateTime(normalized, in: timeZone)
    }

    // MARK: Formatting

    private static let isoFormatterCache = OSAllocatedUnfairLock<[String: ISO8601TimestampFormatter]>(
        initialState: [:]
    )
    private static let canonicalDateFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateFormat = "yyyy-MM-dd HH:mm:ss"
        formatter.timeZone = TimeZone(identifier: "UTC")
        formatter.locale = Locale(identifier: "en_US_POSIX")
        return formatter
    }()

    /// RelativeDateTimeFormatter is not documented thread-safe (unlike
    /// DateFormatter on modern OS releases), so its shared instance is used
    /// only while holding the holder's lock.
    private final class RelativeFormatterHolder: @unchecked Sendable {
        private let formatter: RelativeDateTimeFormatter
        private let lock = NSLock()

        init() {
            let formatter = RelativeDateTimeFormatter()
            formatter.unitsStyle = .abbreviated
            formatter.dateTimeStyle = .numeric
            self.formatter = formatter
        }

        func label(from date: Date, to now: Date) -> String {
            lock.lock()
            defer { lock.unlock() }
            return formatter.localizedString(for: date, relativeTo: now)
        }
    }

    private static let relativeFormatter = RelativeFormatterHolder()

    private static func isoFormatter(for timeZone: TimeZone) -> ISO8601TimestampFormatter {
        isoFormatterCache.withLock { cache in
            if let cached = cache[timeZone.identifier] { return cached }
            let created = ISO8601TimestampFormatter(timeZone: timeZone)
            if cache.count >= 32 {
                cache.removeAll()
            }
            cache[timeZone.identifier] = created
            return created
        }
    }

    private static func isoString(from date: Date, timeZone: TimeZone?) -> String {
        isoFormatter(for: timeZone ?? .current).string(from: date)
    }

    private static func canonicalString(from date: Date) -> String {
        canonicalDateFormatter.string(from: date)
    }

    private static func relativeLabel(from date: Date, to now: Date) -> String {
        relativeFormatter.label(from: date, to: now)
    }
}

/// POSIX-fixed ISO-8601 rendering with second precision.
///
/// The wrapped `ISO8601DateFormatter` is documented thread-safe for formatting,
/// and this wrapper is immutable after initialization, so sharing it across
/// threads is safe.
struct ISO8601TimestampFormatter: @unchecked Sendable {
    private let formatter: ISO8601DateFormatter

    init(timeZone: TimeZone?) {
        formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime]
        if let timeZone {
            formatter.timeZone = timeZone
        } else {
            formatter.timeZone = .current
        }
    }

    func string(from date: Date) -> String {
        formatter.string(from: date)
    }
}

public enum TimestampColumnKind: String, Sendable, Equatable {
    case dateTime
    case timestamp
    case date
}
