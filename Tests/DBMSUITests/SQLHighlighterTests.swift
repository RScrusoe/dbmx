@testable import DBMSUI
import Foundation
import XCTest

final class SQLHighlighterTests: XCTestCase {
    private func kinds(in text: String) -> [(NSRange, SQLToken.Kind)] {
        SQLHighlighter.tokens(in: text).map { ($0.range, $0.kind) }
    }

    private func text(_ source: String, _ range: NSRange) -> String {
        (source as NSString).substring(with: range)
    }

    func testKeywordsAreRecognizedCaseInsensitively() {
        let tokens = SQLHighlighter.tokens(in: "SELECT * FROM users WHERE id = 1")
        let keywordTexts = tokens
            .filter { $0.kind == .keyword }
            .map { text("SELECT * FROM users WHERE id = 1", $0.range) }
        XCTAssertEqual(keywordTexts, ["SELECT", "FROM", "WHERE"])
    }

    func testLowerCaseKeywordsMatch() {
        let tokens = SQLHighlighter.tokens(in: "select 1")
        XCTAssertEqual(tokens.map(\.kind), [.keyword, .number])
    }

    func testStringsIncludingEscapesAndDoubledQuotes() {
        let source = "'it''s' \"quoted\" 'back\\\\slash'"
        let tokens = SQLHighlighter.tokens(in: source)
        XCTAssertEqual(tokens.filter { $0.kind == .string }.count, 3)
        for token in tokens where token.kind == .string {
            let value = text(source, token.range)
            XCTAssertTrue(value.hasPrefix("'") || value.hasPrefix("\""))
            XCTAssertTrue(value.hasSuffix("'") || value.hasSuffix("\""))
        }
    }

    func testUnterminatedStringExtendsToEnd() {
        let source = "SELECT 'oops"
        let tokens = SQLHighlighter.tokens(in: source)
        let stringToken = tokens.first { $0.kind == .string }
        XCTAssertNotNil(stringToken)
        XCTAssertEqual(text(source, stringToken!.range), "'oops")
    }

    func testLineAndBlockComments() {
        let source = "-- note\nSELECT 1 /* mid */ + 2 # tail"
        let tokens = SQLHighlighter.tokens(in: source)
        let comments = tokens.filter { $0.kind == .comment }.map { text(source, $0.range) }
        XCTAssertEqual(comments, ["-- note", "/* mid */", "# tail"])
    }

    func testNumbers() {
        let tokens = SQLHighlighter.tokens(in: "SELECT 1, 2.5, 0xFF")
        XCTAssertEqual(tokens.filter { $0.kind == .number }.count, 3)
    }

    func testKnownFunctionIsMarkedEvenWithoutParens() {
        let tokens = SQLHighlighter.tokens(in: "SELECT count FROM t")
        XCTAssertEqual(tokens.map(\.kind), [.keyword, .function, .keyword])
    }

    func testUnknownWordFollowedByParenIsFunction() {
        let tokens = SQLHighlighter.tokens(in: "SELECT custom_thing(x)")
        XCTAssertEqual(tokens.map(\.kind), [.keyword, .function])
    }

    func testIdentifiersStayUnstyled() {
        let tokens = SQLHighlighter.tokens(in: "SELECT email_address FROM users")
        XCTAssertEqual(tokens.count, 2)
        XCTAssertTrue(tokens.allSatisfy { $0.kind == .keyword })
    }

    func testRangesAreValidUTF16Offsets() {
        let source = "SELECT 'éx' FROM users"
        for token in SQLHighlighter.tokens(in: source) {
            XCTAssertGreaterThanOrEqual(token.range.location, 0)
            XCTAssertLessThanOrEqual(
                token.range.location + token.range.length,
                (source as NSString).length
            )
        }
    }

    func testEmptyInputProducesNoTokens() {
        XCTAssertTrue(SQLHighlighter.tokens(in: "").isEmpty)
    }
}
