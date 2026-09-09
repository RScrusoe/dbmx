import AppKit
import Foundation

public enum GridColumnWidthEstimator {
    public static let minimumWidth: CGFloat = 60
    public static let defaultMaximumWidth: CGFloat = 400
    public static let autoFitMaximumWidth: CGFloat = 1200
    public static let headerMaximumWidth: CGFloat = 500
    public static let headerControlReserve: CGFloat = 44
    public static let cellPadding: CGFloat = 36
    public static let valueTextLimit = 40
    public static let autoFitValueTextLimit = 160
    public static let sampleRowCount = 50
    public static let valueWidthPercentile = 90.0

    public static func estimateTextWidth(_ text: String, charWidth: CGFloat) -> CGFloat {
        var width: CGFloat = 0
        for scalar in text.unicodeScalars {
            width += scalar.value > 0x7E ? charWidth * 2 : charWidth
        }
        return width
    }

    public static func sampleIndexes(rowCount: Int, sampleCount: Int) -> [Int] {
        let limit = max(1, sampleCount)
        guard rowCount > limit else { return Array(0..<rowCount) }
        let head = (limit + 1) / 2
        let tail = limit - head
        return Array(0..<head) + Array((rowCount - tail)..<rowCount)
    }

    public static func percentile(_ values: [CGFloat], _ percentile: Double) -> CGFloat {
        guard !values.isEmpty else { return 0 }
        if percentile >= 100 { return values.max() ?? 0 }
        if values.count == 1 { return values[0] }
        let sorted = values.sorted()
        let index = min(sorted.count - 1, Int((percentile / 100) * Double(sorted.count)))
        return sorted[index]
    }

    public static func width(
        headerTextWidth: CGFloat,
        sampleValueWidths: [CGFloat],
        maxAllowedWidth: CGFloat = defaultMaximumWidth,
        percentile percentileValue: Double = valueWidthPercentile
    ) -> CGFloat {
        let headerWidth = min(headerMaximumWidth, headerTextWidth + headerControlReserve)
        let valueWidth = percentile(sampleValueWidths, percentileValue)
        return max(minimumWidth, round(max(headerWidth, min(maxAllowedWidth, valueWidth))))
    }

    public static func valueWidth(displayText: String, charWidth: CGFloat, textLimit: Int = valueTextLimit) -> CGFloat {
        CGFloat(min(displayText.count, textLimit)) * charWidth + cellPadding
    }

    public static func measure(_ text: String, font: NSFont) -> CGFloat {
        (text as NSString).size(withAttributes: [.font: font]).width
    }
}

@MainActor
public final class GridColumnWidthStore {
    public static let shared = GridColumnWidthStore()
    static let maximumEntries = 128

    struct Entry {
        var widthsByIndex: [Int: CGFloat]
        var userSizedIndexes: Set<Int>
    }

    private var entries: [String: Entry] = [:]
    private var recency: [String] = []

    public init() {}

    func load(key: String, count: Int) -> (widths: [Int: CGFloat], userSized: Set<Int>)? {
        guard let entry = entries[key] else { return nil }
        recency.removeAll { $0 == key }
        recency.insert(key, at: 0)
        guard entry.widthsByIndex.count == count else { return nil }
        return (entry.widthsByIndex, entry.userSizedIndexes)
    }

    func save(key: String, widths: [Int: CGFloat], userSized: Set<Int>) {
        entries[key] = Entry(widthsByIndex: widths, userSizedIndexes: userSized)
        recency.removeAll { $0 == key }
        recency.insert(key, at: 0)
        while recency.count > Self.maximumEntries {
            entries.removeValue(forKey: recency.removeLast())
        }
    }

    func remove(key: String) {
        entries.removeValue(forKey: key)
        recency.removeAll { $0 == key }
    }

    var entryCount: Int { entries.count }
}
