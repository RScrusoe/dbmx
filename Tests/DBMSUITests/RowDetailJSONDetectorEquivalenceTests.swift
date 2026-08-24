@testable import DBMSUI
import DBMSFFI
import XCTest

/// The single-parse `treeIfEligible` must return exactly what the legacy
/// two-parse pair (`isTreeEligible` + `makeTree`) returns for every shape.
final class RowDetailJSONDetectorEquivalenceTests: XCTestCase {
    private func assertEquivalent(
        value: String,
        columnType: String = "TEXT",
        isComplete: Bool = true,
        file: StaticString = #filePath,
        line: UInt = #line
    ) {
        let eligible = RowDetailJSONDetector.isTreeEligible(
            columnType: columnType,
            value: value,
            isComplete: isComplete
        )
        let legacyTree: RowDetailJSONValue? = eligible
            ? RowDetailJSONDetector.makeTree(from: value)
            : nil
        let singlePass = RowDetailJSONDetector.treeIfEligible(
            columnType: columnType,
            value: value,
            isComplete: isComplete
        )
        XCTAssertEqual(singlePass, legacyTree, file: file, line: line)
    }

    private let nestedJSON = #"{"a":{"b":[1,2,{"c":null}],"d":"x"},"e":[true,false]}"#

    func testTypedJSONObjectArrayAndPaddedInput() {
        for type in ["json", "JSON", " jsonb ", "jsonb"] {
            assertEquivalent(value: nestedJSON, columnType: type)
            assertEquivalent(value: "[1,2,3]", columnType: type)
            assertEquivalent(value: "  {\"p\":1}\n", columnType: type)
        }
    }

    func testTypedColumnStillRequiresObjectOrArrayParse() {
        for scalar in ["42", "true", "null", "\"text\"", "not json", "{broken"] {
            assertEquivalent(value: scalar, columnType: "json")
        }
    }

    func testHeuristicCompletenessAndCapCombinations() {
        assertEquivalent(value: nestedJSON, isComplete: true)
        assertEquivalent(value: nestedJSON, isComplete: false)

        let overCap = "{\"k\":\"" + String(repeating: "x", count: RowDetailJSONDetector.maximumHeuristicValueBytes) + "\"}"
        assertEquivalent(value: overCap, isComplete: true)
        assertEquivalent(value: overCap, isComplete: false)

        let underCap = "{\"k\":\"" + String(repeating: "x", count: 300) + "\"}"
        assertEquivalent(value: underCap, isComplete: true)
        assertEquivalent(value: underCap, isComplete: false)
    }

    func testScalarsInvalidAndEmptyInputs() {
        for scalar in ["0", "-1.5e10", "false", "\"\"", "[]{}", "", "   ", "\n\t", "3.14", "{\"a\":" ] {
            assertEquivalent(value: scalar)
            assertEquivalent(value: scalar, columnType: "json")
        }
    }

    func testUnicodeAndDeeplyNestedPayloads() {
        assertEquivalent(value: #"{"emoji":"🌍🚀","cjk":"中文","slash":"/path/"}"#)
        assertEquivalent(value: #"[[[[[["deep"]]]]]]"#)
        assertEquivalent(value: String(repeating: "[", count: 200) + String(repeating: "]", count: 200), columnType: "json")
    }

    func testSingleParseProducesSameTreesAsMakeTree() throws {
        let tree = try XCTUnwrap(RowDetailJSONDetector.treeIfEligible(columnType: "json", value: nestedJSON, isComplete: true))
        XCTAssertEqual(tree, RowDetailJSONDetector.makeTree(from: nestedJSON))
    }
}
