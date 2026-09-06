@testable import DBMSUI
import AppKit
import Foundation
import XCTest

final class JSONHighlighterTests: XCTestCase {
    private var editorFont: NSFont {
        NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
    }

    private func tokens(in text: String) throws -> [JSONToken] {
        try XCTUnwrap(JSONHighlighter.tokens(in: text))
    }

    private func text(_ source: String, _ range: NSRange) -> String {
        (source as NSString).substring(with: range)
    }

    private func color(of attributed: NSAttributedString, at location: Int) -> NSColor? {
        attributed.attribute(.foregroundColor, at: location, effectiveRange: nil) as? NSColor
    }

    func testObjectKeyIsDistinguishedFromStringValue() throws {
        let source = #"{"name":"value"}"#
        let parsed = try tokens(in: source)
        XCTAssertEqual(parsed.map(\.kind), [.punctuation, .objectKey, .punctuation, .stringValue, .punctuation])
        XCTAssertEqual(text(source, parsed[1].range), "\"name\"")
        XCTAssertEqual(text(source, parsed[3].range), "\"value\"")

        let attributed = try XCTUnwrap(JSONHighlighter.highlighted(source, font: editorFont))
        XCTAssertEqual(color(of: attributed, at: parsed[1].range.location), Theme.Syntax.key)
        XCTAssertEqual(color(of: attributed, at: parsed[3].range.location), Theme.Syntax.string)
    }

    func testNestedStructuresKeepTheirRoles() throws {
        let source = #"{"outer":{"list":[1,{"inner":true},null],"tail":"x"},"last":[[]]}"#
        let parsed = try tokens(in: source)
        let keys = parsed.filter { $0.kind == .objectKey }.map { text(source, $0.range) }
        XCTAssertEqual(keys, ["\"outer\"", "\"list\"", "\"inner\"", "\"tail\"", "\"last\""])
        let numbers = parsed.filter { $0.kind == .number }.map { text(source, $0.range) }
        XCTAssertEqual(numbers, ["1"])
        let literals = parsed.filter { $0.kind == .literal }.map { text(source, $0.range) }
        XCTAssertEqual(literals, ["true", "null"])
    }

    func testStringsWithEscapedQuotesAndUnicodeEscapes() throws {
        let source = #"{"said":"she said \"hi\"","hex":"\u0041A","emoji":"\ud83d\ude00"}"#
        let parsed = try tokens(in: source)
        let values = parsed.filter { $0.kind == .stringValue }.map { text(source, $0.range) }
        XCTAssertEqual(values[0], "\"she said \\\"hi\\\"\"")
        XCTAssertEqual(values[1], "\"\\u0041A\"")
        XCTAssertEqual(values[2], "\"\\ud83d\\ude00\"")
        XCTAssertNil(JSONHighlighter.tokens(in: #"{"short":"\u00"}"#))
    }

    func testNumberFormsIncludingNegativeDecimalAndExponent() throws {
        let source = "[0, -12, 3.14, -0.25E+2, 1e-5]"
        let parsed = try tokens(in: source)
        XCTAssertEqual(
            parsed.filter { $0.kind == .number }.map { text(source, $0.range) },
            ["0", "-12", "3.14", "-0.25E+2", "1e-5"]
        )
    }

    func testMalformedNumbersAreRejected() {
        XCTAssertNil(JSONHighlighter.tokens(in: "[01]"))
        XCTAssertNil(JSONHighlighter.tokens(in: "[1.]"))
        XCTAssertNil(JSONHighlighter.tokens(in: "[.5]"))
        XCTAssertNil(JSONHighlighter.tokens(in: "[-]"))
        XCTAssertNil(JSONHighlighter.tokens(in: "[+1]"))
        XCTAssertNil(JSONHighlighter.tokens(in: "[1e]"))
    }

    func testBooleanAndNullLiterals() throws {
        let source = #"[true, false, null]"#
        let parsed = try tokens(in: source)
        XCTAssertEqual(
            parsed.filter { $0.kind == .literal }.map { text(source, $0.range) },
            ["true", "false", "null"]
        )
        XCTAssertEqual(parsed.filter { $0.kind == .punctuation }.count, 4)
    }

    func testInvalidJSONYieldsNothing() {
        XCTAssertNil(JSONHighlighter.tokens(in: ""))
        XCTAssertNil(JSONHighlighter.tokens(in: "{"))
        XCTAssertNil(JSONHighlighter.tokens(in: "{\"a\":}"))
        XCTAssertNil(JSONHighlighter.tokens(in: "{\"a\":1,}"))
        XCTAssertNil(JSONHighlighter.tokens(in: "{} {}"))
        XCTAssertNil(JSONHighlighter.tokens(in: "{'single':1}"))
        XCTAssertNil(JSONHighlighter.tokens(in: "{\"unterminated\":\"abc"))
        XCTAssertNil(JSONHighlighter.tokens(in: "{\"bad\":\"\\q\"}"))
        XCTAssertNil(JSONHighlighter.tokens(in: "{\"control\":\"a" + "\n" + "b\"}"))
        XCTAssertNil(JSONHighlighter.tokens(in: "truthy"))
        XCTAssertNil(JSONHighlighter.tokens(in: "{\"a\" 1}"))
        XCTAssertNil(JSONHighlighter.highlighted("{\"a\":}", font: editorFont))
    }

    func testEmptyObjectAndArrayAreOnlyPunctuation() throws {
        XCTAssertEqual(try tokens(in: "{}").map(\.kind), [.punctuation, .punctuation])
        XCTAssertEqual(try tokens(in: "[]").map(\.kind), [.punctuation, .punctuation])
        XCTAssertNotNil(try tokens(in: #"{"a":{},"b":[],"c":[{}]}"#))
    }

    func testSurroundingWhitespaceIsValid() throws {
        let parsed = try tokens(in: " \t\r\n[1]\n ")
        XCTAssertEqual(parsed.map(\.kind), [.punctuation, .number, .punctuation])
    }

    func testScalarRootsStayValidJSON() throws {
        XCTAssertEqual(try tokens(in: "42").map(\.kind), [.number])
        XCTAssertEqual(try tokens(in: "-7").map(\.kind), [.number])
        XCTAssertEqual(try tokens(in: "true").map(\.kind), [.literal])
        XCTAssertEqual(try tokens(in: "null").map(\.kind), [.literal])
        let stringRoot = try tokens(in: "\"just a string\"")
        XCTAssertEqual(stringRoot.map(\.kind), [.stringValue])
    }

    func testLengthCapBoundsWork() {
        let base = "[1]"
        let paddedToLimit = base + String(repeating: " ", count: JSONHighlighter.maximumHighlightLength - base.count)
        XCTAssertEqual(paddedToLimit.utf16.count, JSONHighlighter.maximumHighlightLength)
        XCTAssertNotNil(JSONHighlighter.tokens(in: paddedToLimit))

        XCTAssertNil(JSONHighlighter.tokens(in: paddedToLimit + " "))
    }

    func testDeepNestingIsRejectedBeforeStackOverflow() throws {
        let moderate = String(repeating: "[", count: 150) + String(repeating: "]", count: 150)
        XCTAssertEqual(try tokens(in: moderate).count, 300)

        let excessive = String(repeating: "[", count: 400) + String(repeating: "]", count: 400)
        XCTAssertNil(JSONHighlighter.tokens(in: excessive))
    }

    func testStyleContractMatchesSpec() throws {
        let source = #"{"k": 1, "flag": true, "s": "v"}"#
        let attributed = try XCTUnwrap(JSONHighlighter.highlighted(source, font: editorFont))
        let nsSource = source as NSString

        XCTAssertEqual(color(of: attributed, at: nsSource.range(of: "\"k\"").location), Theme.Syntax.key)
        XCTAssertEqual(color(of: attributed, at: nsSource.range(of: "1").location), Theme.Syntax.number)
        XCTAssertEqual(color(of: attributed, at: nsSource.range(of: "true").location), Theme.Syntax.literal)
        XCTAssertEqual(color(of: attributed, at: nsSource.range(of: "\"v\"").location), Theme.Syntax.string)
        XCTAssertEqual(color(of: attributed, at: nsSource.range(of: "{").location), .labelColor)
    }

    @MainActor
    func testApplyingJSONStyleRestoresColorsAfterTextViewDefaultColorUpdate() throws {
        let source = #"{"name":"Ada","count":3}"#
        let textView = NSTextView(frame: .zero)
        textView.string = source
        let storage = try XCTUnwrap(textView.textStorage)

        JSONHighlighter.apply(source, to: storage, font: editorFont)
        let keyLocation = (source as NSString).range(of: "\"name\"").location
        let valueLocation = (source as NSString).range(of: "\"Ada\"").location
        XCTAssertEqual(color(of: storage, at: keyLocation), Theme.Syntax.key)
        XCTAssertEqual(color(of: storage, at: valueLocation), Theme.Syntax.string)

        // NSTextView.textColor is a default-color update that resets the
        // storage's foreground attributes. Reapplying the JSON style must
        // restore token colors for the next editor update.
        textView.textColor = NSColor.labelColor
        JSONHighlighter.apply(source, to: storage, font: editorFont)

        XCTAssertEqual(color(of: storage, at: keyLocation), Theme.Syntax.key)
        XCTAssertEqual(color(of: storage, at: valueLocation), Theme.Syntax.string)
    }

    func testObjectKeysRenderSemiboldAtEditorSize() throws {
        let source = #"{"k":1}"#
        let attributed = try XCTUnwrap(JSONHighlighter.highlighted(source, font: editorFont))
        let keyLocation = (source as NSString).range(of: "\"k\"").location
        let keyFont = try XCTUnwrap(attributed.attribute(.font, at: keyLocation, effectiveRange: nil) as? NSFont)
        XCTAssertEqual(keyFont, NSFont.monospacedSystemFont(ofSize: 12, weight: .semibold))
    }

    func testRangesAreValidUTF16Offsets() throws {
        let source = #"{"café":"🌍","x":"\u0000"}"#
        let parsed = try tokens(in: source)
        XCTAssertFalse(parsed.isEmpty)
        let total = (source as NSString).length
        for token in parsed {
            XCTAssertGreaterThanOrEqual(token.range.location, 0)
            XCTAssertLessThanOrEqual(NSMaxRange(token.range), total)
        }
    }
}
