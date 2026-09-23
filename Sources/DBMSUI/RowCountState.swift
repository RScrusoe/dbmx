import DBMSFFI
import Foundation

/// The total-row-count enrichment for the displayed browse page.
///
/// The count is deliberately a separate state from the page itself: it
/// resolves later, it may be unavailable, and it must never delay or fail the
/// page it annotates.
public enum ExplorerRowCountState: Equatable, Sendable {
    case unavailable
    case pending
    case available(ExplorerRowCount)

    /// True while the footer shows an estimate the user may replace with a
    /// measured count. Exact counts and non-count states offer nothing.
    public var offersExactCount: Bool {
        if case let .available(count) = self { return !count.isExact }
        return false
    }

    /// Text for the browse status footer, or `nil` when there is nothing
    /// truthful to say. An estimate is always marked so it cannot be read as a
    /// measured total.
    public var footerText: String? {
        switch self {
        case .unavailable:
            return nil
        case .pending:
            return "of …"
        case let .available(count):
            return count.isExact
                ? "of \(ExplorerRowCountState.exact(count.value))"
                : "of ~\(ExplorerRowCountState.abbreviated(count.value))"
        }
    }

    /// Longer explanation for the footer's tooltip.
    public var helpText: String? {
        switch self {
        case .unavailable:
            return nil
        case .pending:
            return "Counting the rows these filters match…"
        case let .available(count):
            return count.isExact
                ? "\(ExplorerRowCountState.exact(count.value)) rows match the current filters."
                : """
                Approximately \(ExplorerRowCountState.abbreviated(count.value)) rows match the \
                current filters. This is the server's estimate: use Get exact count to measure \
                the matching set.
                """
        }
    }

    static func exact(_ value: UInt64) -> String {
        let formatter = NumberFormatter()
        formatter.numberStyle = .decimal
        return formatter.string(from: NSNumber(value: value)) ?? String(value)
    }

    /// Renders a magnitude, not a figure: an estimate that reads as
    /// `1,234,567` invites a precision it does not have.
    static func abbreviated(_ value: UInt64) -> String {
        let units: [(threshold: UInt64, suffix: String)] = [
            (1_000_000_000, "B"),
            (1_000_000, "M"),
            (1_000, "K")
        ]
        for unit in units where value >= unit.threshold {
            let scaled = Double(value) / Double(unit.threshold)
            let rendered = scaled < 10
                ? String(format: "%.1f", scaled)
                : String(format: "%.0f", scaled)
            return rendered + unit.suffix
        }
        return String(value)
    }
}

/// Identifies which filtered set a count describes.
///
/// Offset, page size, and sort are intentionally excluded: they change the
/// displayed page but not how many rows match, so paging must not re-count.
struct RowCountKey: Equatable, Hashable {
    let table: ExplorerTable
    let filters: [ExplorerTableFilter]
}
