import DBMSFFI
import Foundation

/// Visual tint tokens for kind-aware field rendering. Pure values keep the
/// model testable without SwiftUI colors.
public enum RowDetailFieldTint: Equatable, Sendable {
    case positive
    case negative
}

/// One column of the inspected row, already resolved into presentation-ready
/// values. The panel renders this directly; building it never touches a view
/// or the database.
public struct RowDetailField: Identifiable, Equatable, Sendable {
    /// Column index within the snapshot; stable identity for per-field UI.
    public let id: Int
    public let columnName: String
    public let columnType: String
    public let isPrimaryKey: Bool
    public let isNull: Bool
    public let renderedText: String
    /// Canonical raw value shown under a datetime when its display mode
    /// rewrote the primary text. Nil when there is nothing to disambiguate.
    public let secondaryText: String?
    /// Context caption such as a character count or byte size. Nil when the
    /// value needs no extra context.
    public let caption: String?
    public let tint: RowDetailFieldTint?
    public let usesMonospacedDigits: Bool
    public let isJSONTreeEligible: Bool
    public let jsonTreeRoot: RowDetailJSONValue?
    /// True while only the bounded preview is known and resolution has not
    /// produced (or failed to produce) the complete value yet.
    public let isTruncatedPreview: Bool
    public let copyValue: String
}

/// Builds the typed field list for one retained snapshot row and provides the
/// clamped walk arithmetic for ↑↓ navigation. Zero database access by design:
/// opening or walking rows reads only what the page already carries.
public struct RowDetailModel: Equatable, Sendable {
    public static let longTextCharacterThreshold = 240

    public let tableName: String
    public let rowIndex: Int
    /// 1-based row number including the page offset, matching the toolbar's
    /// "Rows N–M" label.
    public let absoluteRowNumber: Int
    public let fields: [RowDetailField]

    /// Returns nil for non-datetime cells; a non-nil result replaces the raw
    /// display text as the field's primary rendering (F-039 modes).
    public typealias TimestampRenderer = (ExplorerTableCell, ExplorerColumn) -> String?

    public static func build(
        snapshot: ExplorerTableSnapshot,
        rowIndex: Int,
        resolvedValues: [Int: String] = [:],
        timestampRenderer: TimestampRenderer = { _, _ in nil }
    ) -> RowDetailModel? {
        guard
            snapshot.cells.indices.contains(rowIndex),
            !snapshot.columns.isEmpty,
            snapshot.cells[rowIndex].count == snapshot.columns.count
        else { return nil }

        let fields = snapshot.columns.enumerated().map { index, column in
            Self.field(
                index: index,
                column: column,
                cell: snapshot.cells[rowIndex][index],
                resolvedValue: resolvedValues[index],
                timestampRenderer: timestampRenderer
            )
        }
        return RowDetailModel(
            tableName: snapshot.table.name,
            rowIndex: rowIndex,
            absoluteRowNumber: snapshot.offset + rowIndex + 1,
            fields: fields
        )
    }

    /// Walk targets clamp to the page edges instead of wrapping so repeated
    /// arrow presses settle on the first or last visible row.
    public static func nextRowIndex(after index: Int, rowCount: Int) -> Int? {
        guard rowCount > 0 else { return nil }
        return min(max(0, index) + 1, rowCount - 1)
    }

    public static func previousRowIndex(before index: Int, rowCount: Int) -> Int? {
        guard rowCount > 0 else { return nil }
        return max(min(index, rowCount - 1) - 1, 0)
    }

    /// `TableRowExporter.render` always emits a top-level array; the header
    /// action copies exactly one row, so its object is unwrapped. Payloads
    /// that are not a single-element array pass through unchanged.
    public static func unwrappingSingleRowJSON(_ payload: String) -> String {
        let trimmed = payload.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("["), trimmed.hasSuffix("]") else { return trimmed }
        let inner = trimmed.dropFirst().dropLast()
        var depth = 0
        var inString = false
        var escaped = false
        for character in inner {
            if escaped {
                escaped = false
                continue
            }
            if character == "\\", inString {
                escaped = true
                continue
            }
            if character == "\"" {
                inString.toggle()
                continue
            }
            guard !inString else { continue }
            switch character {
            case "{", "[": depth += 1
            case "}", "]": depth -= 1
            case ",": if depth == 0 { return payload }
            default: break
            }
        }
        return inner.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func field(
        index: Int,
        column: ExplorerColumn,
        cell: ExplorerTableCell,
        resolvedValue: String?,
        timestampRenderer: TimestampRenderer
    ) -> RowDetailField {
        let truncatedPreviewPending = cell.isPreviewLikelyTruncated && resolvedValue == nil

        func makeField(
            isNull: Bool = false,
            renderedText: String,
            secondaryText: String? = nil,
            caption: String? = nil,
            tint: RowDetailFieldTint? = nil,
            usesMonospacedDigits: Bool = false,
            isJSONTreeEligible: Bool = false,
            jsonTreeRoot: RowDetailJSONValue? = nil,
            copyValue: String,
            isTruncatedPreview: Bool = false
        ) -> RowDetailField {
            RowDetailField(
                id: index,
                columnName: column.name,
                columnType: column.type,
                isPrimaryKey: column.isPrimaryKey,
                isNull: isNull,
                renderedText: renderedText,
                secondaryText: secondaryText,
                caption: caption,
                tint: tint,
                usesMonospacedDigits: usesMonospacedDigits,
                isJSONTreeEligible: isJSONTreeEligible,
                jsonTreeRoot: jsonTreeRoot,
                isTruncatedPreview: isTruncatedPreview,
                copyValue: copyValue
            )
        }

        switch cell {
        case .null:
            return makeField(isNull: true, renderedText: "—", copyValue: "NULL")

        case let .boolean(value):
            return makeField(
                renderedText: value ? "true" : "false",
                tint: value ? .positive : .negative,
                copyValue: cell.displayText
            )

        case .signedInteger, .unsignedInteger, .floatingPoint, .decimal:
            return makeField(
                renderedText: cell.displayText,
                usesMonospacedDigits: true,
                copyValue: cell.displayText
            )

        case let .bytes(data, _):
            return makeField(
                renderedText: cell.displayText,
                caption: OverviewFormatting.bytes(UInt64(data.count)),
                usesMonospacedDigits: true,
                copyValue: cell.displayText
            )

        case let .date(raw), let .dateTime(raw), let .time(raw):
            let rendered = timestampRenderer(cell, column) ?? raw
            return makeField(
                renderedText: rendered,
                secondaryText: rendered == raw ? nil : raw,
                copyValue: raw
            )

        case let .text(preview, truncated), let .json(preview, truncated):
            let effectiveValue = resolvedValue ?? preview
            let isComplete = resolvedValue != nil || !truncated
            let treeEligible = RowDetailJSONDetector.isTreeEligible(
                columnType: column.type,
                value: effectiveValue,
                isComplete: isComplete
            )
            let treeRoot = treeEligible
                ? RowDetailJSONDetector.makeTree(from: effectiveValue)
                : nil
            return makeField(
                renderedText: effectiveValue,
                caption: Self.characterCountCaption(
                    for: effectiveValue,
                    wasTruncated: truncated && !isComplete
                ),
                isJSONTreeEligible: treeRoot != nil,
                jsonTreeRoot: treeRoot,
                copyValue: treeRoot != nil
                    ? CellEditorSupport.compactJSONForSave(effectiveValue)
                    : effectiveValue,
                isTruncatedPreview: truncatedPreviewPending
            )
        }
    }

    private static func characterCountCaption(for value: String, wasTruncated: Bool) -> String? {
        let count = value.count
        guard wasTruncated || count > longTextCharacterThreshold else { return nil }
        let grouped = count.formatted(.number.locale(Locale(identifier: "en_US")))
        return count == 1 ? "1 character" : "\(grouped) characters"
    }
}
