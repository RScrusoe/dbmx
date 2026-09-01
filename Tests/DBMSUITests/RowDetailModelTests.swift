@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

final class RowDetailModelTests: XCTestCase {
    private let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")

    private func makeSnapshot(
        columns: [ExplorerColumn],
        cells: [[ExplorerTableCell]],
        offset: Int = 0
    ) -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: ExplorerTable(database: database, name: "users"),
            columns: columns,
            cells: cells,
            offset: offset,
            hasMore: false
        )
    }

    // MARK: JSON detection

    func testTypedJSONColumnIsTreeEligibleForObjectArrayAndPaddedInput() {
        XCTAssertTrue(RowDetailJSONDetector.isTreeEligible(columnType: "json", value: "{\"a\":1}", isComplete: true))
        XCTAssertTrue(RowDetailJSONDetector.isTreeEligible(columnType: "json", value: "[1,2]", isComplete: true))
        XCTAssertTrue(RowDetailJSONDetector.isTreeEligible(columnType: " jsonb ", value: "\n {\"a\":1} \r\n", isComplete: false))
    }

    func testTypedJSONColumnStillRequiresObjectOrArrayParse() {
        XCTAssertFalse(RowDetailJSONDetector.isTreeEligible(columnType: "json", value: "{oops", isComplete: true))
        XCTAssertFalse(RowDetailJSONDetector.isTreeEligible(columnType: "json", value: "123", isComplete: true))
        XCTAssertFalse(RowDetailJSONDetector.isTreeEligible(columnType: "json", value: "true", isComplete: true))
        XCTAssertFalse(RowDetailJSONDetector.isTreeEligible(columnType: "json", value: "\"x\"", isComplete: true))
        XCTAssertFalse(RowDetailJSONDetector.isTreeEligible(columnType: "json", value: "null", isComplete: true))
    }

    func testTextCellsRequireCompletenessCapAndStrictParse() {
        XCTAssertTrue(RowDetailJSONDetector.isTreeEligible(columnType: "TEXT", value: "{\"a\":1}", isComplete: true))
        XCTAssertFalse(RowDetailJSONDetector.isTreeEligible(columnType: "TEXT", value: "{\"a\":1}", isComplete: false), "an incomplete value must stay raw even when its preview happens to parse")
        XCTAssertFalse(RowDetailJSONDetector.isTreeEligible(columnType: "VARCHAR(255)", value: "123", isComplete: true))
        XCTAssertFalse(RowDetailJSONDetector.isTreeEligible(columnType: "TEXT", value: "{\"broken\":", isComplete: true))
    }

    func testWhitespacePaddedValidJSONIsDetected() {
        XCTAssertTrue(RowDetailJSONDetector.isTreeEligible(columnType: "", value: "   \n\t{\"k\": [true, null]}\t\n  ", isComplete: true))
        XCTAssertEqual(
            RowDetailJSONDetector.makeTree(from: "   \n\t{\"k\": [true, null]}\t\n  "),
            .object([RowDetailJSONObjectMember(key: "k", value: .array([.boolean(true), .null]))])
        )
    }

    func testHeuristicDetectionStopsAtByteCap() {
        let padding = String(repeating: "a", count: RowDetailJSONDetector.maximumHeuristicValueBytes - 8)
        let atCap = "{\"a\":\"\(padding)\"}"
        XCTAssertEqual(atCap.utf8.count, RowDetailJSONDetector.maximumHeuristicValueBytes)
        XCTAssertTrue(RowDetailJSONDetector.isTreeEligible(columnType: "TEXT", value: atCap, isComplete: true))

        let overCap = "{\"a\":\"\(padding)a\"}"
        XCTAssertGreaterThan(overCap.utf8.count, RowDetailJSONDetector.maximumHeuristicValueBytes)
        XCTAssertFalse(RowDetailJSONDetector.isTreeEligible(columnType: "TEXT", value: overCap, isComplete: true), "a huge flat string just over the cap must stay raw")
    }

    func testTypedJSONColumnsBypassTheByteCap() {
        let padding = String(repeating: "a", count: RowDetailJSONDetector.maximumHeuristicValueBytes)
        let oversizedJSON = "{\"a\":\"\(padding)\"}"
        XCTAssertGreaterThan(oversizedJSON.utf8.count, RowDetailJSONDetector.maximumHeuristicValueBytes)
        XCTAssertTrue(RowDetailJSONDetector.isTreeEligible(columnType: "JSON", value: oversizedJSON, isComplete: true))
    }

    func testDeeplyNestedJSONParsesIntoRecursiveTree() {
        let depth = 300
        let text = String(repeating: "[", count: depth) + String(repeating: "]", count: depth)
        var tree = RowDetailJSONDetector.makeTree(from: text)
        var levels = 0
        while case let .array(items)? = tree, items.count == 1 {
            levels += 1
            tree = items[0]
        }
        XCTAssertEqual(levels, depth - 1, "each level except the empty innermost array holds exactly one child")
        XCTAssertTrue(tree?.isEmptyArray == true)
    }

    // MARK: Field building

    private var allKindColumns: [ExplorerColumn] {
        [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
            ExplorerColumn(name: "flag", type: "TINYINT(1)", isNullable: false),
            ExplorerColumn(name: "score", type: "DECIMAL(10,2)", isNullable: true),
            ExplorerColumn(name: "ratio", type: "DOUBLE", isNullable: true),
            ExplorerColumn(name: "big", type: "BIGINT UNSIGNED", isNullable: true),
            ExplorerColumn(name: "blob", type: "VARBINARY(64)", isNullable: true),
            ExplorerColumn(name: "created_at", type: "DATETIME", isNullable: true),
            ExplorerColumn(name: "taken_on", type: "DATE", isNullable: true),
            ExplorerColumn(name: "duration", type: "TIME", isNullable: true),
            ExplorerColumn(name: "doc", type: "JSON", isNullable: true),
            ExplorerColumn(name: "body", type: "TEXT", isNullable: true),
            ExplorerColumn(name: "missing", type: "VARCHAR(50)", isNullable: true)
        ]
    }

    private var allKindRow: [ExplorerTableCell] {
        [
            .signedInteger(7),
            .boolean(true),
            .decimal("12.30"),
            .floatingPoint(1.5),
            .unsignedInteger(18_446_744_073_709_551_615),
            .bytes(Data([0xde, 0xad]), truncated: false),
            .dateTime("2024-01-02 03:04:05"),
            .date("2024-01-02"),
            .time("10:20:30"),
            .json("{\"z\": 1}", truncated: false),
            .text(String(repeating: "x", count: 250), truncated: false),
            .null
        ]
    }

    private func field(named name: String, in model: RowDetailModel) -> RowDetailField {
        guard let field = model.fields.first(where: { $0.columnName == name }) else {
            fatalError("missing fixture field \(name)")
        }
        return field
    }

    // MARK: Column filter

    private func filterModel() -> RowDetailModel {
        try! XCTUnwrap(RowDetailModel.build(snapshot: makeSnapshot(columns: allKindColumns, cells: [allKindRow]), rowIndex: 0))
    }

    func testFieldFilterWithBlankQueryKeepsEveryFieldInOrder() {
        let model = filterModel()
        XCTAssertEqual(RowDetailModel.fields(model.fields, matching: ""), model.fields)
        XCTAssertEqual(RowDetailModel.fields(model.fields, matching: "   \n "), model.fields, "whitespace-only queries count as blank")
    }

    func testFieldFilterMatchesColumnNamesCaseInsensitivelyAsSubstring() {
        let model = filterModel()

        XCTAssertEqual(
            RowDetailModel.fields(model.fields, matching: "CREATED").map(\.columnName),
            ["created_at"],
            "uppercase queries match lowercase column names"
        )
        XCTAssertEqual(
            RowDetailModel.fields(model.fields, matching: "taken").map(\.columnName),
            ["taken_on"]
        )
    }

    func testFieldFilterWithNoMatchesReturnsEmpty() {
        let model = filterModel()
        XCTAssertTrue(RowDetailModel.fields(model.fields, matching: "zzz_nothing").isEmpty)
    }

    func testFieldFilterPreservesOriginalFieldOrder() {
        let model = filterModel()
        let allNames = model.fields.map(\.columnName)
        let filteredNames = RowDetailModel.fields(model.fields, matching: "_").map(\.columnName)
        XCTAssertEqual(filteredNames, allNames.filter { $0.contains("_") })
    }

    func testNullFieldRendersEmDashAndCopiesSQLNULL() {
        let snapshot = makeSnapshot(columns: [ExplorerColumn(name: "missing", type: "VARCHAR(50)", isNullable: true)], cells: [[.null]])
        let model = try! XCTUnwrap(RowDetailModel.build(snapshot: snapshot, rowIndex: 0))
        let field = model.fields[0]
        XCTAssertTrue(field.isNull)
        XCTAssertEqual(field.renderedText, "—")
        XCTAssertNil(field.secondaryText)
        XCTAssertNil(field.caption)
        XCTAssertNil(field.tint)
        XCTAssertFalse(field.isJSONTreeEligible)
        XCTAssertEqual(field.copyValue, "NULL")
    }

    func testEveryCellKindBuildsWithExpectedPresentation() {
        let snapshot = makeSnapshot(columns: allKindColumns, cells: [allKindRow])
        let model = try! XCTUnwrap(RowDetailModel.build(snapshot: snapshot, rowIndex: 0))

        XCTAssertEqual(model.tableName, "users")
        XCTAssertEqual(model.absoluteRowNumber, 1)

        let id = field(named: "id", in: model)
        XCTAssertTrue(id.isPrimaryKey)
        XCTAssertTrue(id.usesMonospacedDigits)
        XCTAssertEqual(id.copyValue, "7")
        XCTAssertNil(id.tint)

        let flag = field(named: "flag", in: model)
        XCTAssertEqual(flag.renderedText, "true")
        XCTAssertEqual(flag.tint, .positive)
        XCTAssertEqual(flag.copyValue, "1")
        XCTAssertFalse(flag.usesMonospacedDigits)

        let negativeFlagModel = try! XCTUnwrap(RowDetailModel.build(
            snapshot: makeSnapshot(columns: [ExplorerColumn(name: "flag", type: "TINYINT(1)", isNullable: false)], cells: [[.boolean(false)]]),
            rowIndex: 0
        ))
        XCTAssertEqual(negativeFlagModel.fields[0].renderedText, "false")
        XCTAssertEqual(negativeFlagModel.fields[0].tint, .negative)
        XCTAssertEqual(negativeFlagModel.fields[0].copyValue, "0")

        for name in ["score", "ratio", "big"] {
            XCTAssertTrue(field(named: name, in: model).usesMonospacedDigits, name)
            XCTAssertEqual(field(named: name, in: model).copyValue, field(named: name, in: model).renderedText)
        }
        XCTAssertEqual(field(named: "big", in: model).copyValue, "18446744073709551615")

        let blob = field(named: "blob", in: model)
        XCTAssertEqual(blob.renderedText, "0xdead")
        XCTAssertTrue(blob.usesMonospacedDigits)
        XCTAssertEqual(blob.caption, byteLabel(for: 2))
        XCTAssertEqual(blob.copyValue, "0xdead")
    }

    func testDatetimeFieldsHonorActiveDisplayMode() {
        let snapshot = makeSnapshot(columns: allKindColumns, cells: [allKindRow])
        let raw = "2024-01-02 03:04:05"
        let rewritten = "rewritten by mode"
        let renderedModel = try! XCTUnwrap(RowDetailModel.build(snapshot: snapshot, rowIndex: 0) { cell, column in
            guard column.name == "created_at" else { return nil }
            guard case let .dateTime(value) = cell else { return nil }
            return value == raw ? .init(text: rewritten, modeLabel: "Local") : nil
        })
        let createdAt = field(named: "created_at", in: renderedModel)
        XCTAssertEqual(createdAt.renderedText, rewritten)
        XCTAssertEqual(createdAt.secondaryText, raw)
        XCTAssertEqual(createdAt.timestampModeLabel, "Local")
        XCTAssertEqual(createdAt.copyValue, raw)

        let rawModeModel = try! XCTUnwrap(RowDetailModel.build(snapshot: snapshot, rowIndex: 0) { _, _ in nil })
        let rawCreatedAt = field(named: "created_at", in: rawModeModel)
        XCTAssertEqual(rawCreatedAt.renderedText, raw)
        XCTAssertNil(rawCreatedAt.secondaryText)
        XCTAssertNil(rawCreatedAt.timestampModeLabel)

        let dateField = field(named: "taken_on", in: rawModeModel)
        XCTAssertEqual(dateField.renderedText, "2024-01-02")
        let durationField = field(named: "duration", in: rawModeModel)
        XCTAssertEqual(durationField.renderedText, "10:20:30")
        XCTAssertEqual(durationField.copyValue, "10:20:30")
    }

    func testJSONFieldsAreTreeEligibleWithCompactCanonicalCopy() {
        let snapshot = makeSnapshot(columns: allKindColumns, cells: [allKindRow])
        let model = try! XCTUnwrap(RowDetailModel.build(snapshot: snapshot, rowIndex: 0))
        let doc = field(named: "doc", in: model)
        XCTAssertTrue(doc.isJSONTreeEligible)
        XCTAssertEqual(doc.jsonTreeRoot, .object([RowDetailJSONObjectMember(key: "z", value: .number("1"))]))
        XCTAssertEqual(doc.copyValue, "{\"z\":1}")
        XCTAssertNil(doc.caption)
        XCTAssertFalse(doc.isTruncatedPreview)
    }

    func testTextFieldOverCharacterThresholdGetsCaptionWithoutTruncation() {
        let snapshot = makeSnapshot(columns: allKindColumns, cells: [allKindRow])
        let model = try! XCTUnwrap(RowDetailModel.build(snapshot: snapshot, rowIndex: 0))
        let body = field(named: "body", in: model)
        XCTAssertFalse(body.isJSONTreeEligible)
        XCTAssertFalse(body.isTruncatedPreview)
        XCTAssertEqual(body.caption, "250 characters")
        XCTAssertEqual(body.copyValue, body.renderedText)
    }

    func testTruncatedPreviewStaysRawUntilResolvedThenUpgradesToTree() {
        let columns = [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
            ExplorerColumn(name: "payload", type: "JSON", isNullable: true)
        ]
        let snapshot = makeSnapshot(
            columns: columns,
            cells: [[.signedInteger(7), .json("{\"partial\":", truncated: true)]]
        )

        let previewModel = try! XCTUnwrap(RowDetailModel.build(snapshot: snapshot, rowIndex: 0))
        let previewField = previewModel.fields[1]
        XCTAssertFalse(previewField.isJSONTreeEligible)
        XCTAssertTrue(previewField.isTruncatedPreview)
        XCTAssertNotNil(previewField.caption)
        XCTAssertEqual(previewField.copyValue, "{\"partial\":")

        let resolvedModel = try! XCTUnwrap(RowDetailModel.build(
            snapshot: snapshot,
            rowIndex: 0,
            resolvedValues: [1: "{\"full\":true}"]
        ))
        let resolvedField = resolvedModel.fields[1]
        XCTAssertTrue(resolvedField.isJSONTreeEligible)
        XCTAssertFalse(resolvedField.isTruncatedPreview)
        XCTAssertEqual(resolvedField.jsonTreeRoot?.childCount, 1)
        XCTAssertEqual(resolvedField.copyValue, "{\"full\":true}")
        XCTAssertNil(resolvedField.caption, "a resolved complete value no longer needs a truncation caption")
    }

    func testResolvedTextReplacesPreviewInRenderedAndCopyValues() {
        let columns = [
            ExplorerColumn(name: "note", type: "TEXT", isNullable: true)
        ]
        let snapshot = makeSnapshot(columns: columns, cells: [[.text("preview…", truncated: true)]])
        let model = try! XCTUnwrap(RowDetailModel.build(snapshot: snapshot, rowIndex: 0, resolvedValues: [0: "complete text"]))
        XCTAssertEqual(model.fields[0].renderedText, "complete text")
        XCTAssertEqual(model.fields[0].copyValue, "complete text")
        XCTAssertFalse(model.fields[0].isTruncatedPreview)
    }

    func testBuildRejectsOutOfRangeRowsAndMismatchedShapes() {
        let columns = [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)]
        let snapshot = makeSnapshot(columns: columns, cells: [[.signedInteger(1)]])
        XCTAssertNil(RowDetailModel.build(snapshot: snapshot, rowIndex: 1))
        XCTAssertNil(RowDetailModel.build(snapshot: snapshot, rowIndex: -1))
    }

    func testAbsoluteRowNumberIncludesPageOffset() {
        let snapshot = makeSnapshot(
            columns: [ExplorerColumn(name: "id", type: "BIGINT", isNullable: false)],
            cells: [[.signedInteger(51)]],
            offset: 50
        )
        let model = try! XCTUnwrap(RowDetailModel.build(snapshot: snapshot, rowIndex: 0))
        XCTAssertEqual(model.absoluteRowNumber, 51)
    }

    // MARK: Walk arithmetic

    func testWalkClampsAtBothPageEdges() {
        XCTAssertEqual(RowDetailModel.nextRowIndex(after: 0, rowCount: 3), 1)
        XCTAssertEqual(RowDetailModel.nextRowIndex(after: 2, rowCount: 3), 2, "next at the last row clamps instead of wrapping")
        XCTAssertEqual(RowDetailModel.previousRowIndex(before: 0, rowCount: 3), 0, "previous at the first row clamps instead of wrapping")
        XCTAssertEqual(RowDetailModel.previousRowIndex(before: 2, rowCount: 3), 1)
        XCTAssertEqual(RowDetailModel.nextRowIndex(after: 0, rowCount: 1), 0)
        XCTAssertEqual(RowDetailModel.previousRowIndex(before: 0, rowCount: 1), 0)
    }

    func testWalkOnEmptyPageReturnsNothing() {
        XCTAssertNil(RowDetailModel.nextRowIndex(after: 0, rowCount: 0))
        XCTAssertNil(RowDetailModel.previousRowIndex(before: 0, rowCount: 0))
    }

    // MARK: Exporter payload unwrap

    func testSingleRowJSONArrayPayloadIsUnwrappedToObject() {
        XCTAssertEqual(RowDetailModel.unwrappingSingleRowJSON("[{\"id\":7}]"), "{\"id\":7}")
        XCTAssertEqual(RowDetailModel.unwrappingSingleRowJSON(" [ {\"id\":7,\"tags\":[1,{\"a\":2}]} ] "), "{\"id\":7,\"tags\":[1,{\"a\":2}]}")
    }

    func testNonSingleRowPayloadsPassThroughUnchanged() {
        XCTAssertEqual(RowDetailModel.unwrappingSingleRowJSON("{\"id\":7}"), "{\"id\":7}")
        XCTAssertEqual(RowDetailModel.unwrappingSingleRowJSON("[{\"a\":1},{\"b\":2}]"), "[{\"a\":1},{\"b\":2}]")
        XCTAssertEqual(RowDetailModel.unwrappingSingleRowJSON("[{\"s\":\"a,b\"}]"), "{\"s\":\"a,b\"}", "commas inside strings are not top-level separators")
        XCTAssertEqual(RowDetailModel.unwrappingSingleRowJSON("[]"), "")
    }

    // MARK: Helpers

    private func byteLabel(for count: Int) -> String {
        count.formatted(.byteCount(style: .file).locale(Locale(identifier: "en_US")))
    }
}

private extension RowDetailJSONValue {
    var isEmptyArray: Bool {
        if case let .array(items) = self { return items.isEmpty }
        return false
    }
}
