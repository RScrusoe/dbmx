import AppKit

/// One highlighted span in JSON source, expressed in UTF-16 offsets so it
/// maps directly onto NSAttributedString ranges.
public struct JSONToken: Equatable, Sendable {
    public enum Kind: Equatable, Sendable {
        case objectKey
        case stringValue
        case number
        case literal
        case punctuation
    }

    public let range: NSRange
    public let kind: Kind

    public init(range: NSRange, kind: Kind) {
        self.range = range
        self.kind = kind
    }
}

/// Pure JSON tokenizer for the cell value editor's JSON segment. Parsing is
/// strict RFC 8259 grammar (fragments included); any error returns nil so
/// callers fall back to plain text rather than partially colored output.
public enum JSONHighlighter {
    public static let maximumHighlightLength = 262_144

    /// Recursion depth follows container nesting; the cap turns pathological
    /// inputs into "invalid" instead of risking stack exhaustion.
    private static let maximumDepth = 200

    /// Tokenizes valid JSON, or nil when `text` is empty, invalid, or beyond
    /// `maximumHighlightLength`.
    public static func tokens(in text: String) -> [JSONToken]? {
        let ns = text as NSString
        guard ns.length > 0, ns.length <= maximumHighlightLength else { return nil }
        var parser = Parser(ns: ns)
        guard parser.parseValue(depth: 0) else { return nil }
        parser.skipWhitespace()
        guard parser.index == ns.length else { return nil }
        return parser.tokens
    }

    public static func baseAttributes(font: NSFont) -> [NSAttributedString.Key: Any] {
        [.font: font, .foregroundColor: NSColor.labelColor]
    }

    public static func attributes(for kind: JSONToken.Kind, font: NSFont) -> [NSAttributedString.Key: Any] {
        switch kind {
        case .objectKey:
            [
                .foregroundColor: NSColor.systemBlue,
                .font: NSFont.monospacedSystemFont(ofSize: font.pointSize, weight: .semibold),
            ]
        case .stringValue:
            [.foregroundColor: NSColor.systemGreen]
        case .number:
            [.foregroundColor: NSColor.systemOrange]
        case .literal:
            [.foregroundColor: NSColor.systemPurple]
        case .punctuation:
            [:]
        }
    }

    /// Restyles the whole storage: base typography plus token colors when
    /// `text` parses, plain base styling otherwise.
    public static func apply(_ text: String, to storage: NSTextStorage, font: NSFont) {
        let entire = NSRange(location: 0, length: storage.length)
        storage.beginEditing()
        defer { storage.endEditing() }
        storage.setAttributes(baseAttributes(font: font), range: entire)
        guard let tokens = tokens(in: text) else { return }
        for token in tokens where NSMaxRange(token.range) <= storage.length {
            storage.addAttributes(attributes(for: token.kind, font: font), range: token.range)
        }
    }

    public static func highlighted(_ text: String, font: NSFont) -> NSAttributedString? {
        guard let tokens = tokens(in: text) else { return nil }
        let result = NSMutableAttributedString(string: text, attributes: baseAttributes(font: font))
        for token in tokens {
            result.addAttributes(attributes(for: token.kind, font: font), range: token.range)
        }
        return result
    }

    private static func u(_ character: Character) -> unichar { character.utf16.first ?? 0 }

    private static func isWhitespace(_ c: unichar) -> Bool {
        c == u(" ") || c == u("\t") || c == u("\n") || c == u("\r")
    }

    private static func isDigit(_ c: unichar) -> Bool { c >= u("0") && c <= u("9") }

    private static func isHexDigit(_ c: unichar) -> Bool {
        isDigit(c) || (c >= u("a") && c <= u("f")) || (c >= u("A") && c <= u("F"))
    }

    private struct Parser {
        let ns: NSString
        var index = 0
        private(set) var tokens: [JSONToken] = []

        var length: Int { ns.length }

        subscript(position: Int) -> unichar {
            position < length ? ns.character(at: position) : 0
        }

        mutating func skipWhitespace() {
            while index < length, isWhitespace(self[index]) {
                index += 1
            }
        }

        mutating func parseValue(depth: Int) -> Bool {
            guard depth < maximumDepth else { return false }
            skipWhitespace()
            guard index < length else { return false }
            let c = self[index]
            if c == u("{") { return parseObject(depth: depth) }
            if c == u("[") { return parseArray(depth: depth) }
            if c == u("\"") { return parseString(asKey: false) }
            if c == u("t") { return parseLiteral("true") }
            if c == u("f") { return parseLiteral("false") }
            if c == u("n") { return parseLiteral("null") }
            if c == u("-") || isDigit(c) { return parseNumber() }
            return false
        }

        mutating func parseObject(depth: Int) -> Bool {
            appendPunctuation()
            skipWhitespace()
            if index < length, self[index] == u("}") {
                appendPunctuation()
                return true
            }
            while true {
                skipWhitespace()
                guard index < length, self[index] == u("\"") else { return false }
                guard parseString(asKey: true) else { return false }
                skipWhitespace()
                guard index < length, self[index] == u(":") else { return false }
                appendPunctuation()
                guard parseValue(depth: depth + 1) else { return false }
                skipWhitespace()
                guard index < length else { return false }
                if self[index] == u(",") {
                    appendPunctuation()
                    continue
                }
                guard self[index] == u("}") else { return false }
                appendPunctuation()
                return true
            }
        }

        mutating func parseArray(depth: Int) -> Bool {
            appendPunctuation()
            skipWhitespace()
            if index < length, self[index] == u("]") {
                appendPunctuation()
                return true
            }
            while true {
                guard parseValue(depth: depth + 1) else { return false }
                skipWhitespace()
                guard index < length else { return false }
                if self[index] == u(",") {
                    appendPunctuation()
                    continue
                }
                guard self[index] == u("]") else { return false }
                appendPunctuation()
                return true
            }
        }

        mutating func parseString(asKey: Bool) -> Bool {
            let start = index
            index += 1
            while index < length {
                let c = self[index]
                if c == u("\"") {
                    index += 1
                    tokens.append(
                        JSONToken(
                            range: NSRange(location: start, length: index - start),
                            kind: asKey ? .objectKey : .stringValue
                        )
                    )
                    return true
                }
                if c == u("\\") {
                    index += 1
                    guard index < length else { return false }
                    let escape = self[index]
                    index += 1
                    if escape == u("u") {
                        guard index + 4 <= length else { return false }
                        for offset in 0..<4 where !isHexDigit(self[index + offset]) {
                            return false
                        }
                        index += 4
                    } else {
                        switch escape {
                        case u("\""), u("\\"), u("/"), u("b"), u("f"), u("n"), u("r"), u("t"):
                            break
                        default:
                            return false
                        }
                    }
                    continue
                }
                if c < 0x20 { return false }
                index += 1
            }
            return false
        }

        mutating func parseNumber() -> Bool {
            let start = index
            if self[index] == u("-") {
                index += 1
            }
            guard index < length else { return false }
            if self[index] == u("0") {
                index += 1
            } else if isDigit(self[index]) {
                while index < length, isDigit(self[index]) {
                    index += 1
                }
            } else {
                return false
            }
            if index < length, self[index] == u(".") {
                index += 1
                guard index < length, isDigit(self[index]) else { return false }
                while index < length, isDigit(self[index]) {
                    index += 1
                }
            }
            if index < length, self[index] == u("e") || self[index] == u("E") {
                index += 1
                if index < length, self[index] == u("+") || self[index] == u("-") {
                    index += 1
                }
                guard index < length, isDigit(self[index]) else { return false }
                while index < length, isDigit(self[index]) {
                    index += 1
                }
            }
            tokens.append(JSONToken(range: NSRange(location: start, length: index - start), kind: .number))
            return true
        }

        mutating func parseLiteral(_ word: String) -> Bool {
            let wordLength = (word as NSString).length
            guard index + wordLength <= length else { return false }
            let range = NSRange(location: index, length: wordLength)
            guard ns.substring(with: range) == word else { return false }
            tokens.append(JSONToken(range: range, kind: .literal))
            index += wordLength
            return true
        }

        mutating func appendPunctuation() {
            tokens.append(JSONToken(range: NSRange(location: index, length: 1), kind: .punctuation))
            index += 1
        }
    }
}
