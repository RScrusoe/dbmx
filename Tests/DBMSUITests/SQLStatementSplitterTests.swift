@testable import DBMSUI
import Foundation
import XCTest

final class SQLStatementSplitterTests: XCTestCase {
    func testSplitsOnlyOnUnquotedSemicolons() {
        let source = "SELECT 'a;b'; SELECT \"c;d\"; SELECT `x;y`; SELECT 'it''s';"

        XCTAssertEqual(
            SQLStatementSplitter.statements(in: source).map(\.text),
            ["SELECT 'a;b'", "SELECT \"c;d\"", "SELECT `x;y`", "SELECT 'it''s'"]
        )
    }

    func testSemicolonsInsideCommentsAndCommentOnlySegmentsAreIgnored() {
        let source = "-- header;\nSELECT 1; /* tail; */ ; # another;\nSELECT 2;"

        XCTAssertEqual(
            SQLStatementSplitter.statements(in: source).map(\.text),
            ["-- header;\nSELECT 1", "# another;\nSELECT 2"]
        )
    }

    func testEscapedQuotesAndBacktickIdentifiersDoNotEndAStatement() {
        let source = "SELECT 'it\\';still'; SELECT `a``;b`; SELECT \"x\\\";y\""

        XCTAssertEqual(SQLStatementSplitter.statements(in: source).count, 3)
    }

    func testUnterminatedQuoteRemainsOneSegmentForBackendValidation() {
        let source = "SELECT 'unfinished; SELECT 2"

        XCTAssertEqual(SQLStatementSplitter.statements(in: source).map(\.text), [source])
    }

    func testCaretChoosesContainingStatementAndReasonableGapFallbacks() throws {
        let source = "SELECT 1;\n\nSELECT 2; -- trailing; comment"
        let ns = source as NSString
        let secondStart = ns.range(of: "SELECT 2").location
        let first = try XCTUnwrap(SQLStatementSplitter.statement(containingUTF16Offset: 2, in: source))
        let second = try XCTUnwrap(SQLStatementSplitter.statement(containingUTF16Offset: secondStart, in: source))
        let separator = try XCTUnwrap(SQLStatementSplitter.statement(containingUTF16Offset: ns.range(of: ";").location, in: source))
        let trailing = try XCTUnwrap(SQLStatementSplitter.statement(containingUTF16Offset: ns.length - 2, in: source))

        XCTAssertEqual(first.text, "SELECT 1")
        XCTAssertEqual(second.text, "SELECT 2")
        XCTAssertEqual(separator.text, "SELECT 1")
        XCTAssertEqual(trailing.text, "SELECT 2")
    }

    func testOutOfRangeCaretClampsToFirstOrLastStatement() throws {
        let source = "SELECT 1; SELECT 2"

        XCTAssertEqual(
            try XCTUnwrap(SQLStatementSplitter.statement(containingUTF16Offset: -1, in: source)).text,
            "SELECT 1"
        )
        XCTAssertEqual(
            try XCTUnwrap(SQLStatementSplitter.statement(containingUTF16Offset: 10_000, in: source)).text,
            "SELECT 2"
        )
    }

    func testDelimiterDirectiveKeepsProcedureBodyAsOneSegment() {
        let source = """
            DELIMITER //
            CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END //
            DELIMITER ;
            SELECT 3;
            """

        XCTAssertEqual(
            SQLStatementSplitter.statements(in: source).map(\.text),
            ["CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END", "SELECT 3"]
        )
    }

    func testDelimiterDirectiveIsCaseInsensitiveAndResettable() {
        let source = "delimiter $$\nSELECT 1 $$\nDELIMITER ;\nSELECT 2;"

        XCTAssertEqual(
            SQLStatementSplitter.statements(in: source).map(\.text),
            ["SELECT 1", "SELECT 2"]
        )
    }

    func testDelimiterInsideStringsAndCommentsIsIgnored() {
        let source = "DELIMITER //\nSELECT '//', \"//\" /* // */;\nSELECT 1 //"

        XCTAssertEqual(
            SQLStatementSplitter.statements(in: source).map(\.text),
            ["SELECT '//', \"//\" /* // */;\nSELECT 1"]
        )
    }

    func testDelimiterDirectiveRequiresLineStart() {
        // Mid-line, DELIMITER is ordinary text: the directive is ignored and
        // the custom delimiter never engages, so `//` stays literal.
        let source = "SELECT 1; DELIMITER //\nSELECT 2 //"

        XCTAssertEqual(
            SQLStatementSplitter.statements(in: source).map(\.text),
            ["SELECT 1", "DELIMITER //\nSELECT 2 //"]
        )
    }
}
