@testable import DBMSUI
import Foundation
import XCTest

final class CellEditorSupportTests: XCTestCase {
    func testShortSingleLineScalarStaysInline() {
        XCTAssertEqual(
            CellEditorSupport.presentation(for: "Ada", inlineCharacterLimit: 10),
            .inline
        )
        XCTAssertFalse(CellEditorSupport.shouldUseModalEditor(for: "Ada", inlineCharacterLimit: 10))
    }

    func testLongMultilineAndJSONValuesUseModalEditor() {
        XCTAssertEqual(
            CellEditorSupport.presentation(for: "123456", inlineCharacterLimit: 5),
            .modal
        )
        XCTAssertEqual(CellEditorSupport.presentation(for: "first\nsecond"), .modal)
        XCTAssertEqual(CellEditorSupport.presentation(for: "{\"name\":\"Ada\"}"), .modal)
        XCTAssertEqual(CellEditorSupport.presentation(for: "42"), .inline)
        XCTAssertEqual(CellEditorSupport.presentation(for: "x", columnType: " JSON "), .modal)
    }

    func testJSONDetectionDistinguishesValidScalarAndInvalidInput() {
        XCTAssertTrue(CellEditorSupport.isJSON("  [1, true, null]  "))
        XCTAssertTrue(CellEditorSupport.isJSON("42"))
        XCTAssertFalse(CellEditorSupport.isJSON("{not JSON}"))
        XCTAssertTrue(CellEditorSupport.isStructuredJSON("{\"ok\":true}"))
        XCTAssertTrue(CellEditorSupport.isStructuredJSON("[1, 2]"))
        XCTAssertFalse(CellEditorSupport.isStructuredJSON("42"))
    }

    func testJSONEditingIsPrettyAndSaveIsCompact() {
        let input = " {\"name\": \"Ada\", \"roles\": [\"admin\", \"reader\"]} "

        XCTAssertEqual(
            CellEditorSupport.valueForEditing(input),
            "{\n  \"name\" : \"Ada\",\n  \"roles\" : [\n    \"admin\",\n    \"reader\"\n  ]\n}"
        )
        XCTAssertEqual(
            CellEditorSupport.valueForSave(CellEditorSupport.valueForEditing(input)),
            "{\"name\":\"Ada\",\"roles\":[\"admin\",\"reader\"]}"
        )
    }

    func testInvalidJSONSavePreservesTextExactly() {
        let invalid = "{\"name\": }"

        XCTAssertNil(CellEditorSupport.prettyPrintedJSON(invalid))
        XCTAssertEqual(CellEditorSupport.valueForEditing(invalid), invalid)
        XCTAssertEqual(CellEditorSupport.valueForSave(invalid), invalid)
        XCTAssertEqual(CellEditorSupport.valueForSave("  ordinary text  "), "  ordinary text  ")
    }

    func testFindMatchesAreCaseInsensitiveNonOverlappingAndCounted() {
        let text = "Ada ada ADA database"
        let ranges = CellEditorSupport.findMatchRanges(in: text, query: "ada")

        XCTAssertEqual(ranges.count, 3)
        XCTAssertEqual(ranges.map { String(text[$0]) }, ["Ada", "ada", "ADA"])
        XCTAssertEqual(CellEditorSupport.findMatchCount(in: text, query: "ADA"), 3)
        XCTAssertEqual(CellEditorSupport.findMatchRanges(in: text, query: ""), [])
    }

    func testFindNSRangesRespectUTF16Offsets() {
        let text = "é Ada ADA"

        XCTAssertEqual(
            CellEditorSupport.findMatchNSRanges(in: text, query: "ada"),
            [NSRange(location: 2, length: 3), NSRange(location: 6, length: 3)]
        )
    }
}
