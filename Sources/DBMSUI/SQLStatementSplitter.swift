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
///
/// A `DELIMITER` directive on its own line (case-insensitive, leading blanks
/// allowed) switches the separator — and is itself swallowed, never sent to
/// the server — so `CREATE PROCEDURE` / `TRIGGER` / `FUNCTION` bodies that
/// contain `;` survive as one segment. An empty directive resets to `;`.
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
        var delimiter = ";"
        var delimiterLength = 1
        var atLineStart = true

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

        /// Matches a `DELIMITER <token>` directive when one starts at `offset`
        /// (the line start, before any leading blanks). Returns the new
        /// delimiter text and the offset of the line end.
        func matchDirective(at offset: Int) -> (delimiter: String, lineEnd: Int)? {
            var cursor = offset
            while cursor < length, scalar(at: cursor) == 9 || scalar(at: cursor) == 32 {
                cursor += 1
            }
            guard cursor + 9 <= length,
                  text.substring(with: NSRange(location: cursor, length: 9)).lowercased() == "delimiter"
            else { return nil }
            let after = cursor + 9
            if after < length {
                let next = scalar(at: after)
                guard next == 9 || next == 10 || next == 12 || next == 13 || next == 32 else {
                    return nil
                }
            }
            var lineEnd = after
            while lineEnd < length {
                let value = scalar(at: lineEnd)
                if value == 10 || value == 13 { break }
                lineEnd += 1
            }
            let token = text.substring(with: NSRange(location: after, length: lineEnd - after))
                .trimmingCharacters(in: .whitespacesAndNewlines)
            return (token, lineEnd)
        }

        /// True when the active delimiter starts at `offset`.
        func matchesDelimiter(at offset: Int) -> Bool {
            guard offset + delimiterLength <= length else { return false }
            return text.substring(with: NSRange(location: offset, length: delimiterLength)) == delimiter
        }

        /// Consumes one line break at `index` when present.
        func consumeLineBreak() {
            if scalar(at: index) == 13 {
                index += 1
                if scalar(at: index) == 10 { index += 1 }
            } else if scalar(at: index) == 10 {
                index += 1
            }
        }

        while index < length {
            let current = scalar(at: index)

            switch comment {
            case .line:
                if current == 10 || current == 13 { comment = .none }
                atLineStart = current == 10 || current == 13
                index += 1
                continue
            case .block:
                if current == 42, scalar(at: index + 1) == 47 {
                    comment = .none
                    index += 2
                } else {
                    atLineStart = current == 10 || current == 13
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
                atLineStart = false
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
                atLineStart = false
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
                atLineStart = false
            case .none:
                if atLineStart, let directive = matchDirective(at: index) {
                    // The directive line is a client convention, not SQL:
                    // close any pending segment before it and swallow the line.
                    append(end: index)
                    index = directive.lineEnd
                    consumeLineBreak()
                    delimiter = directive.delimiter.isEmpty ? ";" : directive.delimiter
                    delimiterLength = (delimiter as NSString).length
                    start = index
                    hasCode = false
                    atLineStart = true
                } else if matchesDelimiter(at: index) {
                    append(end: index, rangeEnd: index + delimiterLength)
                    index += delimiterLength
                    start = index
                    hasCode = false
                    atLineStart = false
                } else if current == 45, scalar(at: index + 1) == 45 {
                    comment = .line
                    atLineStart = false
                    index += 2
                } else if current == 35 {
                    comment = .line
                    atLineStart = false
                    index += 1
                } else if current == 47, scalar(at: index + 1) == 42 {
                    comment = .block
                    atLineStart = false
                    index += 2
                } else if current == 39 {
                    quote = .single
                    hasCode = true
                    atLineStart = false
                    index += 1
                } else if current == 34 {
                    quote = .double
                    hasCode = true
                    atLineStart = false
                    index += 1
                } else if current == 96 {
                    quote = .backtick
                    hasCode = true
                    atLineStart = false
                    index += 1
                } else {
                    if !isWhitespace(current) { hasCode = true }
                    atLineStart = current == 10 || current == 13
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
        statement(
            containingUTF16Offset: utf16Offset,
            in: statements(in: source),
            utf16Length: (source as NSString).length
        )
    }

    /// Same lookup over segments the caller already split. Editor renders ask
    /// this on every caret move, so they must not rescan the whole buffer.
    public static func statement(
        containingUTF16Offset utf16Offset: Int,
        in segments: [SQLStatementSegment],
        utf16Length: Int
    ) -> SQLStatementSegment? {
        guard !segments.isEmpty else { return nil }
        let offset = max(0, min(utf16Offset, utf16Length))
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
