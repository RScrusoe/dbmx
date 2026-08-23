import Foundation

/// Pure formatting for the table overview screen. Locale is pinned so the
/// overview renders identically on every machine and stays unit-testable
/// without AppKit views.
public enum OverviewFormatting {
    private static let locale = Locale(identifier: "en_US")
    private static let missingValue = "—"

    /// Humanizes a byte count ("4 KB", "1.07 GB"); em-dash when unreported.
    public static func bytes(_ value: UInt64?) -> String {
        guard let value else { return missingValue }
        let clamped = Int(clamping: value)
        return clamped.formatted(
            .byteCount(style: .file).locale(locale)
        )
    }

    /// Humanizes an estimated row/cardinality count with grouping; em-dash
    /// when the engine did not report one.
    public static func count(_ value: UInt64?) -> String {
        guard let value else { return missingValue }
        return value.formatted(.number.locale(locale))
    }

    /// Combines the table charset and collation into one property value.
    /// Collation names already encode their charset, but showing both makes
    /// non-UTF8 tables obvious at a glance.
    public static func characterSet(collation: String?, charset: String?) -> String? {
        switch (charset, collation) {
        case let (charset?, collation?): "\(charset) / \(collation)"
        case let (charset?, nil): charset
        case let (nil, collation?): collation
        case (nil, nil): nil
        }
    }
}
