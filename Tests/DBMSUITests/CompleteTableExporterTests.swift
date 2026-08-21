@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

final class CompleteTableExporterTests: XCTestCase {
    private let table = ExplorerTable(
        database: ExplorerDatabase(profileID: "profile", name: "tenant"),
        name: "events"
    )

    private var columns: [ExplorerColumn] {
        [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false),
            ExplorerColumn(name: "name", type: "VARCHAR(255)", isNullable: true)
        ]
    }

    func testCompleteExportsReadEveryPageWithoutUsingClipboard() async throws {
        let first = ExplorerTableSnapshot(
            table: table,
            columns: columns,
            rows: [["1", "Ada"], ["2", "Grace"]],
            offset: 0,
            hasMore: true
        )
        let second = ExplorerTableSnapshot(
            table: table,
            columns: columns,
            rows: [["3", "NULL"]],
            offset: 2,
            hasMore: false
        )

        for format in CompleteTableExportFormat.allCases {
            let destination = FileManager.default.temporaryDirectory
                .appendingPathComponent("mydbms-export-\(format.fileExtension)-\(UUID().uuidString)")
            defer { try? FileManager.default.removeItem(at: destination) }

            let count = try await CompleteTableExporter.export(
                table: table,
                format: format,
                destination: destination,
                loadPage: { request in
                    switch request.offset {
                    case 0: return first
                    case 2: return second
                    default: XCTFail("unexpected export offset \(request.offset)"); return second
                    }
                }
            )

            XCTAssertEqual(count, 3)
            let output = try String(contentsOf: destination, encoding: .utf8)
            switch format {
            case .csv:
                XCTAssertEqual(output, "id,name\r\n1,Ada\r\n2,Grace\r\n3,\r\n")
            case .json:
                XCTAssertEqual(output, "[{\"id\":1,\"name\":\"Ada\"},{\"id\":2,\"name\":\"Grace\"},{\"id\":3,\"name\":null}]")
            case .jsonLines:
                XCTAssertEqual(output, "{\"id\":1,\"name\":\"Ada\"}\n{\"id\":2,\"name\":\"Grace\"}\n{\"id\":3,\"name\":null}\n")
            case .sql:
                XCTAssertEqual(
                    output,
                    "INSERT INTO `events` (`id`, `name`) VALUES\n(1, 'Ada'),\n(2, 'Grace');\nINSERT INTO `events` (`id`, `name`) VALUES\n(3, NULL);\n"
                )
            }
        }
    }

    func testEmptyCSVStillWritesColumnHeaders() async throws {
        let destination = FileManager.default.temporaryDirectory
            .appendingPathComponent("mydbms-empty-export-\(UUID().uuidString).csv")
        defer { try? FileManager.default.removeItem(at: destination) }
        let table = self.table
        let columns = self.columns

        let count = try await CompleteTableExporter.export(
            table: table,
            format: .csv,
            destination: destination,
            loadPage: { _ in
                ExplorerTableSnapshot(table: table, columns: columns, rows: [], offset: 0, hasMore: false)
            }
        )

        XCTAssertEqual(count, 0)
        XCTAssertEqual(try String(contentsOf: destination, encoding: .utf8), "id,name\r\n")
    }
}
