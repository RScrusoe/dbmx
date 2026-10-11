import XCTest
@testable import DBMSUI

/// The row detail tree draws each row as one selectable run so a drag lifts a
/// whole line. These tests pin the text behind that run, because the copy is
/// silent when it is wrong: a value that lost its quotes still pastes, it just
/// no longer parses.
final class RowDetailJSONNodeTextTests: XCTestCase {

    func testALiftedRowContainsBothKeyAndValue() {
        let row = RowDetailJSONNodeText.row(key: "email", value: .string("ada@example.com"))

        XCTAssertEqual(row.line, "email \"ada@example.com\"")
    }

    func testTheDocumentRootHasNoKey() {
        let root = RowDetailJSONNodeText.row(key: nil, value: .string("hello"))

        XCTAssertEqual(root.line, "\"hello\"")
    }

    func testStringLeavesKeepTheirQuotes() {
        // A lifted row is `name "Ada"` — a display line, not a JSON fragment,
        // so it is not parseable on its own and is not meant to be. What matters
        // is that the quotes survive, so the fragment still reads as the value
        // it came from instead of as bare text.
        let row = RowDetailJSONNodeText.row(key: "name", value: .string("Ada"))

        XCTAssertEqual(row.line, "name \"Ada\"")
        XCTAssertEqual(RowDetailJSONNodeText.leafValue(for: .string("Ada")), "\"Ada\"")
        XCTAssertEqual(
            try? JSONSerialization.jsonObject(
                with: Data(RowDetailJSONNodeText.leafValue(for: .string("Ada")).utf8),
                options: [.fragmentsAllowed]
            ) as? String,
            "Ada"
        )
    }

    func testScalarLeavesRenderTheirJSONLiteral() {
        XCTAssertEqual(RowDetailJSONNodeText.leafValue(for: .null), "null")
        XCTAssertEqual(RowDetailJSONNodeText.leafValue(for: .boolean(true)), "true")
        XCTAssertEqual(RowDetailJSONNodeText.leafValue(for: .boolean(false)), "false")
        XCTAssertEqual(RowDetailJSONNodeText.leafValue(for: .number("42")), "42")
        XCTAssertEqual(RowDetailJSONNodeText.leafValue(for: .number("-1.5e3")), "-1.5e3")
    }

    func testNumberTextIsPreservedVerbatim() {
        // A JSON number is carried as text precisely so precision and exponent
        // notation survive. Reformatting it here would make the panel disagree
        // with the database.
        XCTAssertEqual(
            RowDetailJSONNodeText.leafValue(for: .number("123456789012345678901234567890")),
            "123456789012345678901234567890"
        )
        XCTAssertEqual(RowDetailJSONNodeText.leafValue(for: .number("0.10")), "0.10")
    }

    func testContainerLeavesShowTheirChildCount() {
        // The collapsed state of a subtree, and what a selection over a
        // collapsed node copies.
        XCTAssertEqual(
            RowDetailJSONNodeText.leafValue(for: .array([.null, .boolean(true)])),
            "[2]"
        )
        let object = RowDetailJSONValue.object([
            RowDetailJSONObjectMember(key: "a", value: .null),
            RowDetailJSONObjectMember(key: "b", value: .null),
            RowDetailJSONObjectMember(key: "c", value: .null),
        ])
        XCTAssertEqual(RowDetailJSONNodeText.leafValue(for: object), "{3}")
    }

    func testAnEmptyContainerDoesNotRenderAsAbsent() {
        XCTAssertEqual(RowDetailJSONNodeText.leafValue(for: .array([])), "[0]")
        XCTAssertEqual(RowDetailJSONNodeText.leafValue(for: .object([])), "{0}")
    }

    func testArrayElementKeysAreRenderedAsWritten() {
        let row = RowDetailJSONNodeText.row(key: "[0]", value: .string("first"))

        XCTAssertEqual(row.line, "[0] \"first\"")
    }

    func testKeysContainingSpacesDoNotBecomeAmbiguous() {
        // A single space separates key from value, so a key that itself ends in
        // whitespace stays visually distinct and the value is never lost.
        let row = RowDetailJSONNodeText.row(key: "spaced key ", value: .number("1"))

        XCTAssertEqual(row.line, "spaced key  1")
        XCTAssertTrue(row.line.hasSuffix(" 1"))
    }

    func testEveryLeafOfARealDocumentHasSelectableText() {
        // Guards against a new RowDetailJSONValue case rendering an empty row,
        // which would look selectable and copy nothing.
        let json = #"{"a":null,"b":true,"c":7,"d":"s","e":[1],"f":{"g":1}}"#
        let root = RowDetailJSONDetector.treeIfEligible(
            columnType: "json",
            value: json,
            isComplete: true
        )

        var lines: Set<String> = []
        func walk(_ value: RowDetailJSONValue, key: String?) {
            lines.insert(RowDetailJSONNodeText.row(key: key, value: value).line)
            switch value {
            case let .array(items):
                items.forEach { walk($0, key: nil) }
            case let .object(members):
                members.forEach { walk($0.value, key: $0.key) }
            default:
                break
            }
        }
        if let root { walk(root, key: nil) }

        XCTAssertFalse(lines.isEmpty)
        XCTAssertTrue(lines.allSatisfy { !$0.trimmingCharacters(in: .whitespaces).isEmpty })
        // Compared as a set: the tree sorts object keys, so render order is not
        // part of the contract.
        XCTAssertTrue(lines.isSuperset(of: [
            "a null",
            "b true",
            "c 7",
            "d \"s\"",
            "e [1]",
            "f {1}",
            "g 1",
        ]), "Unexpected rows: \(lines.sorted())")
    }
}