@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

/// Golden JSONL output captured from the pre-linearization implementation.
/// The hoisted/linearized refactor must reproduce these bytes exactly for
/// every value type, and must stay byte-equal to the legacy per-row render.
final class JSONLinesGoldenTests: XCTestCase {
    static let table = ExplorerTable(
        database: ExplorerDatabase(profileID: "profile", name: "tenant"),
        name: "events"
    )

    static var columns: [ExplorerColumn] {
        [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false),
            ExplorerColumn(name: "name", type: "VARCHAR(255)", isNullable: true),
            ExplorerColumn(name: "score", type: "DOUBLE", isNullable: true),
            ExplorerColumn(name: "flag", type: "TINYINT(1)", isNullable: false),
            ExplorerColumn(name: "payload", type: "JSON", isNullable: true),
            ExplorerColumn(name: "note", type: "TEXT", isNullable: true),
            ExplorerColumn(name: "ratio", type: "DECIMAL(10,2)", isNullable: true)
        ]
    }

    static func goldenPage() -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: columns,
            cells: [
                [
                    .signedInteger(1),
                    .text("plain", truncated: false),
                    .floatingPoint(3.5),
                    .boolean(true),
                    .json("{\"b\":[1,2],\"a\":\"x\"}", truncated: false),
                    .text("line\nbreak", truncated: false),
                    .decimal("12.30")
                ],
                [
                    .signedInteger(-42),
                    .text("quote\"back\\slash", truncated: false),
                    .floatingPoint(-0.125),
                    .boolean(false),
                    .json("[true,null,{\"nested\":\"/slash/\"}]", truncated: false),
                    .text("tab\tvt\u{0B}bell\u{08}ff\u{0C}cr\rnlone\u{01}unit\u{1F}", truncated: false),
                    .decimal("12.30")
                ],
                [
                    .unsignedInteger(18_446_744_073_709_551_615),
                    .text("emoji 🌍 CJK 中文 combining é́ slash / kept", truncated: false),
                    .floatingPoint(1e21),
                    .boolean(true),
                    .json("\"scalar string\"", truncated: false),
                    .text("bounded preview", truncated: true),
                    .decimal("-0.01")
                ],
                [
                    .null,
                    .text("", truncated: false),
                    .null,
                    .boolean(false),
                    .null,
                    .null,
                    .decimal("9999999999.99")
                ]
            ],
            offset: 0,
            hasMore: false
        )
    }

    /// The legacy per-row rendering path kept as the equivalence oracle.
    static func legacyJSONLines(snapshot: ExplorerTableSnapshot) throws -> String {
        try snapshot.cells.indices.map { index in
            let content = try TableRowExporter.render(
                snapshot: snapshot,
                selectedRows: IndexSet(integer: index),
                format: .json
            )
            return String(content.dropFirst().dropLast())
        }.joined(separator: "\n") + "\n"
    }

    func testPageOutputStaysByteIdenticalToLegacyPerRowRender() throws {
        let page = Self.goldenPage()
        XCTAssertEqual(try TableRowExporter.renderJSONLines(snapshot: page, selectedRows: IndexSet(0..<4)), try Self.legacyJSONLines(snapshot: page))
    }

    func testCompleteJSONLExportMatchesGoldenBytes() async throws {
        let page = Self.goldenPage()
        let destination = FileManager.default.temporaryDirectory
            .appendingPathComponent("mydbms-jsonl-golden-\(UUID().uuidString).jsonl")
        defer { try? FileManager.default.removeItem(at: destination) }

        let exportPage = ExplorerTableExportPage(
            table: page.table,
            columns: page.columns,
            cells: page.cells,
            hasMore: false,
            nextPrimaryKey: nil
        )
        let count = try await CompleteTableExporter.export(
            table: Self.table,
            format: .jsonLines,
            destination: destination,
            loadPage: { _ in exportPage }
        )

        XCTAssertEqual(count, 4)
        let output = try String(contentsOf: destination, encoding: .utf8)
        XCTAssertEqual(output, Self.goldenJSONLOutput)
    }

    static let goldenJSONLOutput = """
    {"id":1,"name":"plain","score":3.5,"flag":true,"payload":{"b":[1,2],"a":"x"},"note":"line\\nbreak","ratio":12.3}
    {"id":-42,"name":"quote\\"back\\\\slash","score":-0.125,"flag":false,"payload":[true,null,{"nested":"/slash/"}],"note":"tab\\tvt\\u000bbell\\bff\\fcr\\rnlone\\u0001unit\\u001f","ratio":12.3}
    {"id":18446744073709551615,"name":"emoji 🌍 CJK 中文 combining é́ slash / kept","score":1e+21,"flag":true,"payload":"scalar string","note":"bounded preview","ratio":-0.01}
    {"id":null,"name":"","score":null,"flag":false,"payload":null,"note":null,"ratio":9999999999.99}
    """ + "\n"
}
