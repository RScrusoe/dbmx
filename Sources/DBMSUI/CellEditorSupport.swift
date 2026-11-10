import Foundation

/// The two editor surfaces available for a table cell value.
public enum CellEditorPresentation: Sendable, Equatable {
    case inline
    case modal
}

/// Pure value-editor utilities shared by SwiftUI and AppKit entry points.
///
/// These helpers intentionally do not know about views, persistence, or
/// database clients. A caller can use the formatted value for display in a
/// modal editor and the save value when committing the editor contents.
public enum CellEditorSupport {
    public static let defaultInlineCharacterLimit = 160
    public static let automaticCopyCharacterLimit = 50

    /// Returns `.modal` for structured JSON, JSON-typed columns, multiline
    /// values, or values longer than the inline limit. Empty and short,
    /// single-line scalar values remain inline.
    public static func presentation(
        for value: String,
        columnType: String? = nil,
        inlineCharacterLimit: Int = defaultInlineCharacterLimit
    ) -> CellEditorPresentation {
        let normalizedType = columnType?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let isJSONColumn = normalizedType == "json" || normalizedType == "jsonb"
        let isMultiline = value.contains("\n") || value.contains("\r")
        let isLong = value.count > max(0, inlineCharacterLimit)

        if isJSONColumn || isStructuredJSON(value) || isMultiline || isLong {
            return .modal
        }
        return .inline
    }

    /// Convenience form for callers that only need a Boolean decision.
    public static func shouldUseModalEditor(
        for value: String,
        columnType: String? = nil,
        inlineCharacterLimit: Int = defaultInlineCharacterLimit
    ) -> Bool {
        presentation(
            for: value,
            columnType: columnType,
            inlineCharacterLimit: inlineCharacterLimit
        ) == .modal
    }

    /// Reports whether `value` is valid JSON, including scalar JSON values.
    /// Use `isStructuredJSON(_:)` when deciding whether a cell contains an
    /// object or array that benefits from a modal editor.
    public static func isJSON(_ value: String) -> Bool {
        parseJSON(value) != nil
    }

    /// Reports whether `value` is a valid JSON object or array. Scalar values
    /// such as `42` and `true` are valid JSON but generally remain inline.
    public static func isStructuredJSON(_ value: String) -> Bool {
        guard let object = parseJSON(value) else { return false }
        return object is [Any] || object is [String: Any]
    }

    /// Pretty-prints valid JSON for editing. Invalid or empty input returns
    /// `nil`, allowing callers to keep ordinary text in its original form.
    public static func prettyPrintedJSON(_ value: String) -> String? {
        guard let data = jsonData(value) else { return nil }
        do {
            let object = try JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed])
            let prettyData = try JSONSerialization.data(
                withJSONObject: object,
                options: [.prettyPrinted, .fragmentsAllowed, .withoutEscapingSlashes]
            )
            return String(data: prettyData, encoding: .utf8)
        } catch {
            return nil
        }
    }

    /// Returns the canonical compact JSON representation for valid JSON.
    /// Non-JSON input is returned unchanged; this is important for ordinary
    /// text cells because saving an editor must not rewrite their contents.
    public static func compactJSONForSave(_ value: String) -> String {
        guard let data = jsonData(value) else { return value }
        do {
            let object = try JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed])
            let compactData = try JSONSerialization.data(
                withJSONObject: object,
                options: [.fragmentsAllowed, .withoutEscapingSlashes]
            )
            return String(data: compactData, encoding: .utf8) ?? value
        } catch {
            return value
        }
    }

    /// The single definition of "what the editor shows, and therefore what a
    /// copy yields" for a raw database value. JSON is pretty-printed so the
    /// pasted text is readable; every other value — including datetime
    /// strings, which the editor *also* previews as interpreted local time —
    /// keeps its raw database text. Copying must never rewrite a value, so
    /// there is no third formatting rule for the clipboard.
    public static func editorPayload(for value: String) -> String {
        isJSON(value) ? (prettyPrintedJSON(value) ?? value) : value
    }

    /// What opening the cell value inspector should place on the clipboard.
    public enum CellEditorAutoCopy: Equatable, Sendable {
        /// Copy this exact payload now. It is always the text the editor
        /// displays, so the clipboard can never disagree with a later ⌘C.
        case copy(String)
        /// Leave the clipboard alone.
        case skip
    }

    /// Decides the clipboard contents when the cell value inspector opens.
    ///
    /// The editor selects its whole value on open so the user can copy
    /// immediately, and mirrors that onto the clipboard so a paste needs no
    /// extra keystroke. Three rules, each of which exists because breaking it
    /// is silent and wrong rather than loud:
    ///
    /// - **One-shot.** Later typing and JSON/Text mode switches must not fight
    ///   the user's clipboard.
    /// - **Never a bounded preview.** A large cell opens showing a truncated
    ///   preview until the complete-value read resolves. Copying the preview
    ///   would hand the user truncated JSON that looks complete. When the read
    ///   fails the preview is all there is, so nothing is copied.
    /// - **Never empty**, so opening an empty cell cannot clear the clipboard.
    ///
    /// The caller must invoke this once the editor has settled on its final
    /// text, so no "still loading" state is needed here.
    public static func autoCopyDecision(
        displayedText: String,
        completeValueLoadFailed: Bool,
        hasAlreadyCopied: Bool
    ) -> CellEditorAutoCopy {
        guard !hasAlreadyCopied, !completeValueLoadFailed else { return .skip }
        let payload = editorPayload(for: displayedText)
        guard !payload.isEmpty else { return .skip }
        guard displayedText.count <= automaticCopyCharacterLimit else { return .skip }
        return .copy(payload)
    }

    /// Formats valid JSON for the editor and otherwise preserves the value.
    public static func valueForEditing(_ value: String) -> String {
        prettyPrintedJSON(value) ?? value
    }

    /// Applies the save rule used by the value editor: valid JSON is compacted
    /// while ordinary or currently-invalid text is preserved exactly.
    public static func valueForSave(_ value: String) -> String {
        compactJSONForSave(value)
    }

    /// Finds non-overlapping, case-insensitive matches as String-index ranges.
    /// An empty query has no matches.
    public static func findMatchRanges(in text: String, query: String) -> [Range<String.Index>] {
        guard !query.isEmpty, !text.isEmpty else { return [] }

        var ranges: [Range<String.Index>] = []
        var searchStart = text.startIndex
        while searchStart < text.endIndex,
              let match = text.range(
                  of: query,
                  options: [.caseInsensitive],
                  range: searchStart..<text.endIndex
              ) {
            ranges.append(match)
            searchStart = match.upperBound
        }
        return ranges
    }

    /// Finds the same matches as UTF-16 ranges, ready for NSTextView and
    /// other AppKit APIs.
    public static func findMatchNSRanges(in text: String, query: String) -> [NSRange] {
        findMatchRanges(in: text, query: query).map { range in
            NSRange(range, in: text)
        }
    }

    public static func findMatchCount(in text: String, query: String) -> Int {
        findMatchRanges(in: text, query: query).count
    }

    private static func jsonData(_ value: String) -> Data? {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        return trimmed.data(using: .utf8)
    }

    private static func parseJSON(_ value: String) -> Any? {
        guard let data = jsonData(value) else { return nil }
        return try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed])
    }
}
