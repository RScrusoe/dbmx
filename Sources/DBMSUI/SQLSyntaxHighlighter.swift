import AppKit

/// One highlighted span in SQL source, expressed in UTF-16 offsets so it maps
/// directly onto NSAttributedString ranges.
public struct SQLToken: Equatable, Sendable {
    public enum Kind: Hashable, Sendable {
        case keyword
        case string
        case comment
        case number
        case function
    }

    public let range: NSRange
    public let kind: Kind

    public init(range: NSRange, kind: Kind) {
        self.range = range
        self.kind = kind
    }
}

/// Pure SQL tokenizer used by the query editor. It favors predictable,
/// bounded behavior over full grammar awareness: an unterminated string or
/// comment simply extends to the end of the text.
public enum SQLHighlighter {
    public static let keywords: Set<String> = [
        "select", "from", "where", "and", "or", "not", "null", "is", "in", "like", "between",
        "order", "group", "by", "having", "limit", "offset", "join", "left", "right", "inner",
        "outer", "cross", "on", "as", "distinct", "case", "when", "then", "else", "end",
        "union", "all", "exists", "asc", "desc", "with",
    ]

    public static let functions: Set<String> = [
        "count", "sum", "avg", "min", "max", "coalesce", "ifnull", "nullif", "cast", "concat",
        "substring", "trim", "upper", "lower", "length", "round", "abs", "now", "date_format",
        "unix_timestamp", "left", "right", "locate", "replace", "if",
    ]

    /// Tokenizes `text` into highlightable spans. Keywords and functions are
    /// recognized case-insensitively; a word immediately followed by "(" is
    /// treated as a function even when unknown.
    public static func tokens(in text: String) -> [SQLToken] {
        func u(_ character: Character) -> unichar { unichar(character.asciiValue ?? 0) }

        var tokens: [SQLToken] = []
        let ns = text as NSString
        let length = ns.length
        var index = 0

        func scalar(at offset: Int) -> unichar { offset < length ? ns.character(at: offset) : 0 }

        while index < length {
            let c = scalar(at: index)

            // Line comments: -- and # to end of line.
            let isLineComment = (c == u("-") && scalar(at: index + 1) == u("-")) || c == u("#")
            if isLineComment {
                let start = index
                while index < length, scalar(at: index) != u("\n") {
                    index += 1
                }
                tokens.append(SQLToken(range: NSRange(location: start, length: index - start), kind: .comment))
                continue
            }

            // Block comments.
            if c == u("/"), scalar(at: index + 1) == u("*") {
                let start = index
                index += 2
                while index < length {
                    if scalar(at: index) == u("*"), scalar(at: index + 1) == u("/") {
                        index += 2
                        break
                    }
                    index += 1
                }
                tokens.append(SQLToken(range: NSRange(location: start, length: index - start), kind: .comment))
                continue
            }

            // Single-quoted strings with '' and backslash escapes.
            if c == u("'") {
                let start = index
                index += 1
                while index < length {
                    let inner = scalar(at: index)
                    if inner == u("\\") {
                        index += 2
                        continue
                    }
                    if inner == u("'") {
                        if scalar(at: index + 1) == u("'") {
                            index += 2
                            continue
                        }
                        index += 1
                        break
                    }
                    index += 1
                }
                tokens.append(SQLToken(range: NSRange(location: start, length: min(index, length) - start), kind: .string))
                continue
            }

            // Double-quoted strings.
            if c == u("\"") {
                let start = index
                index += 1
                while index < length {
                    let inner = scalar(at: index)
                    if inner == u("\\") {
                        index += 2
                        continue
                    }
                    index += 1
                    if inner == u("\"") { break }
                }
                tokens.append(SQLToken(range: NSRange(location: start, length: min(index, length) - start), kind: .string))
                continue
            }

            // Numbers.
            if c >= u("0"), c <= u("9") {
                let start = index
                while index < length, isNumberChar(scalar(at: index)) {
                    index += 1
                }
                tokens.append(SQLToken(range: NSRange(location: start, length: index - start), kind: .number))
                continue
            }

            // Words.
            if isWordStart(c) {
                let start = index
                while index < length, isWordChar(scalar(at: index)) {
                    index += 1
                }
                let word = ns.substring(with: NSRange(location: start, length: index - start)).lowercased()
                let next = scalar(at: index)
                let kind: SQLToken.Kind
                if functions.contains(word) || next == u("(") {
                    kind = .function
                } else if keywords.contains(word) {
                    kind = .keyword
                } else {
                    continue
                }
                tokens.append(SQLToken(range: NSRange(location: start, length: index - start), kind: kind))
                continue
            }

            index += 1
        }
        return tokens
    }

    /// Applies token attributes over the default style, replacing all prior
    /// attributes in the storage.
    public static func apply(
        _ tokens: [SQLToken],
        to storage: NSTextStorage,
        base: [NSAttributedString.Key: Any]
    ) {
        let entire = NSRange(location: 0, length: storage.length)
        // Batched so the layout manager sees one edit instead of one per token.
        // Each kind's dictionary is built once per pass: keyword attributes
        // create a monospaced font, which is too costly to repeat per token.
        var attributesByKind: [SQLToken.Kind: [NSAttributedString.Key: Any]] = [:]
        storage.beginEditing()
        storage.setAttributes(base, range: entire)
        for token in tokens where token.range.location + token.range.length <= storage.length {
            let attributes = attributesByKind[token.kind] ?? attributes(for: token.kind)
            attributesByKind[token.kind] = attributes
            storage.addAttributes(attributes, range: token.range)
        }
        storage.endEditing()
    }

    public static func attributes(for kind: SQLToken.Kind) -> [NSAttributedString.Key: Any] {
        switch kind {
        case .keyword:
            [.foregroundColor: Theme.Syntax.keyword, .font: NSFont.monospacedSystemFont(ofSize: 13, weight: .semibold)]
        case .function:
            [.foregroundColor: Theme.Syntax.function]
        case .string:
            [.foregroundColor: Theme.Syntax.string]
        case .number:
            [.foregroundColor: Theme.Syntax.number]
        case .comment:
            [.foregroundColor: Theme.Syntax.comment]
        }
    }

    /// ASCII only: the tokenizer compares against literals, and `asciiValue`
    /// avoids the UTF-16 view on every comparison in the per-character loop.
    private static func u(_ character: Character) -> unichar { unichar(character.asciiValue ?? 0) }

    private static func isNumberChar(_ c: unichar) -> Bool {
        (c >= u("0") && c <= u("9"))
            || c == u(".")
            || c == u("x")
            || (c >= u("a") && c <= u("f"))
            || (c >= u("A") && c <= u("F"))
    }

    private static func isWordStart(_ c: unichar) -> Bool {
        (c >= u("a") && c <= u("z"))
            || (c >= u("A") && c <= u("Z"))
            || c == u("_")
    }

    private static func isWordChar(_ c: unichar) -> Bool {
        isWordStart(c) || (c >= u("0") && c <= u("9"))
    }
}
