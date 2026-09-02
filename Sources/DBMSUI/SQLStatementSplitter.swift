import Foundation

/// One executable SQL segment from an editor buffer. `range` includes the
/// separator when there is one so a caret on `;` still belongs to that query.
public struct SQLStatementSegment: Equatable, Sendable {
    public let text: String
    public let range: NSRange

    public init(text: String, range: NSRange) {
        self.text = text
        self.range = range
    }
}

/// Splits editor text without treating semicolons inside strings, identifiers,
/// or comments as statement boundaries.
public enum SQLStatementSplitter {
    private enum Quote {
        case none, single, double, backtick
    }

    private enum Comment {
        case none, line, block
    }

    public static func statements(in source: String) -> [SQLStatementSegment] {
        let text = source as NSString
        let length = text.length
        var segments: [SQLStatementSegment] = []
        var start = 0
        var index = 0
        var quote = Quote.none
        var comment = Comment.none
        var hasCode = false

        func scalar(at offset: Int) -> unichar {
            offset < length ? text.character(at: offset) : 0
        }

        func append(end: Int, rangeEnd: Int? = nil) {
            guard hasCode else { return }
            let raw = text.substring(with: NSRange(location: start, length: end - start))
            let statement = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !statement.isEmpty else { return }
            segments.append(SQLStatementSegment(
                text: statement,
                range: NSRange(location: start, length: (rangeEnd ?? end) - start)
            ))
        }

        while index < length {
            let current = scalar(at: index)

            switch comment {
            case .line:
                if current == 10 || current == 13 { comment = .none }
                index += 1
                continue
            case .block:
                if current == 42, scalar(at: index + 1) == 47 {
                    comment = .none
                    index += 2
                } else {
                    index += 1
                }
                continue
            case .none:
                break
            }

            switch quote {
            case .single:
                if current == 92 {
                    index += min(2, length - index)
                } else if current == 39 {
                    if scalar(at: index + 1) == 39 {
                        index += 2
                    } else {
                        quote = .none
                        index += 1
                    }
                } else {
                    index += 1
                }
            case .double:
                if current == 92 {
                    index += min(2, length - index)
                } else if current == 34 {
                    if scalar(at: index + 1) == 34 {
                        index += 2
                    } else {
                        quote = .none
                        index += 1
                    }
                } else {
                    index += 1
                }
            case .backtick:
                if current == 96 {
                    if scalar(at: index + 1) == 96 {
                        index += 2
                    } else {
                        quote = .none
                        index += 1
                    }
                } else {
                    index += 1
                }
            case .none:
                if current == 45, scalar(at: index + 1) == 45 {
                    comment = .line
                    index += 2
                } else if current == 35 {
                    comment = .line
                    index += 1
                } else if current == 47, scalar(at: index + 1) == 42 {
                    comment = .block
                    index += 2
                } else if current == 39 {
                    quote = .single
                    hasCode = true
                    index += 1
                } else if current == 34 {
                    quote = .double
                    hasCode = true
                    index += 1
                } else if current == 96 {
                    quote = .backtick
                    hasCode = true
                    index += 1
                } else if current == 59 {
                    append(end: index, rangeEnd: index + 1)
                    start = index + 1
                    hasCode = false
                    index += 1
                } else {
                    if !isWhitespace(current) { hasCode = true }
                    index += 1
                }
            }
        }

        append(end: length)
        return segments
    }

    /// Returns the segment under `utf16Offset`. Blank/comment-only gaps use
    /// the next query, while text after the final query uses the last query.
    public static func statement(
        containingUTF16Offset utf16Offset: Int,
        in source: String
    ) -> SQLStatementSegment? {
        let segments = statements(in: source)
        guard !segments.isEmpty else { return nil }
        let offset = max(0, min(utf16Offset, (source as NSString).length))
        if let current = segments.first(where: {
            offset >= $0.range.location && offset < $0.range.location + $0.range.length
        }) {
            return current
        }
        return segments.first(where: { $0.range.location > offset }) ?? segments.last
    }

    private static func isWhitespace(_ value: unichar) -> Bool {
        value == 9 || value == 10 || value == 11 || value == 12 || value == 13 || value == 32
    }
}
