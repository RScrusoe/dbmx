@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

@MainActor
final class RowDetailViewModelTests: XCTestCase {
    private final class OpCounter: @unchecked Sendable {
        private let lock = NSLock()
        private var count = 0

        func bump() { lock.withLock { count += 1 } }
        var value: Int { lock.withLock { count } }
    }

    private let database = ExplorerDatabase(profileID: "profile-a", name: "tenant_a")
    private let table = ExplorerTable(database: ExplorerDatabase(profileID: "profile-a", name: "tenant_a"), name: "users")
    private let otherTable = ExplorerTable(database: ExplorerDatabase(profileID: "profile-a", name: "tenant_a"), name: "audit_events")

    private let columns = [
        ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
        ExplorerColumn(name: "payload", type: "JSON", isNullable: true),
        ExplorerColumn(name: "note", type: "VARCHAR(255)", isNullable: true)
    ]

    private func makeSnapshot(offset: Int = 0) -> ExplorerTableSnapshot {
        ExplorerTableSnapshot(
            table: table,
            columns: columns,
            cells: [
                [.signedInteger(7), .json("{\"partial\":", truncated: true), .text("hello", truncated: false)],
                [.signedInteger(8), .null, .text("world", truncated: false)]
            ],
            offset: offset,
            hasMore: offset == 0
        )
    }

    private struct Fixture {
        let viewModel: ExplorerViewModel
        let counter: OpCounter
        let readCellTargets: ReadTargetRecorder
    }

    private final class ReadTargetRecorder: @unchecked Sendable {
        private let lock = NSLock()
        private var entries: [(targetColumn: String, primaryKeyValues: [ExplorerPrimaryKeyValue])] = []

        func append(targetColumn: String, primaryKeyValues: [ExplorerPrimaryKeyValue]) {
            lock.withLock { entries.append((targetColumn, primaryKeyValues)) }
        }

        var all: [(targetColumn: String, primaryKeyValues: [ExplorerPrimaryKeyValue])] {
            lock.withLock { entries }
        }
    }

    private func makeFixture(
        snapshot: ExplorerTableSnapshot? = nil,
        readCellResult: @escaping @Sendable () throws -> String? = { "{\"full\":true,\"extra\":42}" }
    ) async -> Fixture {
        let page = snapshot ?? makeSnapshot()
        let counter = OpCounter()
        let recorder = ReadTargetRecorder()
        let table = self.table
        let otherTable = self.otherTable
        let client = GeneratedExplorerClient(operations: .init(
            profiles: { [] },
            save: { _ in throw ExplorerClientError.bindingsUnavailable },
            delete: { _ in },
            test: { _ in },
            searchDatabases: { _, _, _ in .init(items: [], hasMore: false) },
            resolveDatabase: { _, _ in nil },
            tables: { _, _ in .init(items: [table, otherTable], hasMore: false) },
            browse: { _, _, _ in counter.bump(); return page },
            browseInSession: { _, _, _, _ in counter.bump(); return page },
            updateCell: { _, _, _ in counter.bump() },
            readCell: { _, _, targetColumn, primaryKeyValues in
                counter.bump()
                recorder.append(targetColumn: targetColumn, primaryKeyValues: primaryKeyValues)
                return try readCellResult()
            }
        ))
        let viewModel = ExplorerViewModel(client: client)
        viewModel.select(table: table)
        await settle()
        guard case .loaded = viewModel.tableState else {
            fatalError("fixture failed to load its page")
        }
        return Fixture(viewModel: viewModel, counter: counter, readCellTargets: recorder)
    }

    func testOpenWalkAndCloseIssueZeroClientCalls() async {
        let fixture = await makeFixture()
        let baseline = fixture.counter.value

        fixture.viewModel.openRowDetail(at: 0)
        fixture.viewModel.walkRowDetail(by: 1)
        fixture.viewModel.walkRowDetail(by: -1)
        fixture.viewModel.walkRowDetail(by: -1)
        await settle()
        XCTAssertEqual(fixture.viewModel.rowDetailRowIndex, 0)
        XCTAssertEqual(fixture.counter.value, baseline)

        fixture.viewModel.closeRowDetail()
        await settle()

        XCTAssertNil(fixture.viewModel.rowDetailRowIndex)
        XCTAssertTrue(fixture.viewModel.rowDetailResolvedCellValues.isEmpty)
        XCTAssertEqual(fixture.counter.value, baseline, "opening, walking, and closing must never touch the client")
    }

    func testOpenIgnoresOutOfRangeRows() async {
        let fixture = await makeFixture()
        fixture.viewModel.openRowDetail(at: 99)
        XCTAssertNil(fixture.viewModel.rowDetailRowIndex)
        fixture.viewModel.openRowDetail(at: -1)
        XCTAssertNil(fixture.viewModel.rowDetailRowIndex)
    }

    func testResolveReadsExactlyOneFullCellWithPrimaryKeyTargeting() async {
        let fixture = await makeFixture()
        fixture.viewModel.openRowDetail(at: 0)

        await fixture.viewModel.resolveTruncatedRowDetailFields()

        let reads = fixture.readCellTargets.all
        XCTAssertEqual(reads.count, 1, "only the single truncated field should be resolved")
        XCTAssertEqual(reads.first?.targetColumn, "payload")
        XCTAssertEqual(reads.first?.primaryKeyValues, [ExplorerPrimaryKeyValue(column: "id", value: "7")])
        XCTAssertEqual(fixture.viewModel.rowDetailResolvedCellValues[1], "{\"full\":true,\"extra\":42}")
        XCTAssertNil(fixture.viewModel.rowDetailResolvedCellValues[0])
        XCTAssertNil(fixture.viewModel.rowDetailResolvedCellValues[2])
    }

    func testResolvedValuesClearWhenMovingToAnotherRow() async {
        let fixture = await makeFixture()
        fixture.viewModel.openRowDetail(at: 0)
        await fixture.viewModel.resolveTruncatedRowDetailFields()
        XCTAssertEqual(fixture.viewModel.rowDetailResolvedCellValues[1], "{\"full\":true,\"extra\":42}")

        fixture.viewModel.walkRowDetail(by: 1)

        XCTAssertEqual(fixture.viewModel.rowDetailRowIndex, 1)
        XCTAssertTrue(fixture.viewModel.rowDetailResolvedCellValues.isEmpty)
    }

    func testResolveFailureKeepsPreviewSilently() async {
        let fixture = await makeFixture(
            readCellResult: { throw ExplorerClientError.operation(message: "read failed") }
        )
        fixture.viewModel.openRowDetail(at: 0)

        await fixture.viewModel.resolveTruncatedRowDetailFields()

        XCTAssertTrue(fixture.viewModel.rowDetailResolvedCellValues.isEmpty, "a failed read degrades to the preview instead of erroring the panel")
        XCTAssertNotNil(fixture.viewModel.rowDetailRowIndex)
        XCTAssertEqual(fixture.readCellTargets.all.count, 1)
    }

    func testResolveDoesNothingWithoutTruncatedFields() async {
        let plainColumns = [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
            ExplorerColumn(name: "note", type: "VARCHAR(50)", isNullable: true)
        ]
        let plainSnapshot = ExplorerTableSnapshot(
            table: table,
            columns: plainColumns,
            cells: [[.signedInteger(1), .text("short", truncated: false)]],
            offset: 0,
            hasMore: false
        )
        let fixture = await makeFixture(snapshot: plainSnapshot)
        fixture.viewModel.openRowDetail(at: 0)
        let baseline = fixture.counter.value

        await fixture.viewModel.resolveTruncatedRowDetailFields()

        XCTAssertEqual(fixture.readCellTargets.all.count, 0)
        XCTAssertEqual(fixture.counter.value, baseline)
    }

    func testResolveDoesNothingForTablesWithoutPrimaryKey() async {
        let keylessColumns = [
            ExplorerColumn(name: "note", type: "TEXT", isNullable: true)
        ]
        let keylessSnapshot = ExplorerTableSnapshot(
            table: table,
            columns: keylessColumns,
            cells: [[.text(String(repeating: "x", count: 300), truncated: true)]],
            offset: 0,
            hasMore: false
        )
        let fixture = await makeFixture(snapshot: keylessSnapshot)
        fixture.viewModel.openRowDetail(at: 0)
        let baseline = fixture.counter.value

        await fixture.viewModel.resolveTruncatedRowDetailFields()

        XCTAssertEqual(fixture.readCellTargets.all.count, 0)
        XCTAssertEqual(fixture.counter.value, baseline)
    }

    func testWalkClampsAtPageBoundsInsteadOfWrapping() async {
        let fixture = await makeFixture()

        fixture.viewModel.openRowDetail(at: 0)
        fixture.viewModel.walkRowDetail(by: -1)
        XCTAssertEqual(fixture.viewModel.rowDetailRowIndex, 0, "walking up from the first row clamps to it")

        fixture.viewModel.openRowDetail(at: 1)
        fixture.viewModel.walkRowDetail(by: 1)
        XCTAssertEqual(fixture.viewModel.rowDetailRowIndex, 1, "walking down from the last row clamps to it")
    }

    func testPageMoveResetsRowDetailState() async {
        let fixture = await makeFixture()
        fixture.viewModel.openRowDetail(at: 1)
        await fixture.viewModel.resolveTruncatedRowDetailFields()
        XCTAssertNotNil(fixture.viewModel.rowDetailRowIndex)

        fixture.viewModel.nextPage()
        await settle()

        XCTAssertNil(fixture.viewModel.rowDetailRowIndex)
        XCTAssertTrue(fixture.viewModel.rowDetailResolvedCellValues.isEmpty)
    }

    func testRefreshResetsRowDetailState() async {
        let fixture = await makeFixture()
        fixture.viewModel.openRowDetail(at: 0)
        XCTAssertNotNil(fixture.viewModel.rowDetailRowIndex)

        fixture.viewModel.refreshTable()
        await settle()

        XCTAssertNil(fixture.viewModel.rowDetailRowIndex)
    }

    func testTableSwitchResetsRowDetailState() async {
        let fixture = await makeFixture()
        fixture.viewModel.openRowDetail(at: 0)
        XCTAssertNotNil(fixture.viewModel.rowDetailRowIndex)

        fixture.viewModel.select(table: otherTable)
        await settle()

        XCTAssertNil(fixture.viewModel.rowDetailRowIndex)
        XCTAssertEqual(fixture.viewModel.selectedTable, otherTable)
    }

    func testTabSwitchResetsRowDetailState() async {
        let fixture = await makeFixture()
        fixture.viewModel.openRowDetail(at: 0)
        await fixture.viewModel.resolveTruncatedRowDetailFields()
        XCTAssertNotNil(fixture.viewModel.rowDetailRowIndex)

        fixture.viewModel.addContext()
        await settle()

        XCTAssertNil(fixture.viewModel.rowDetailRowIndex)
        XCTAssertTrue(fixture.viewModel.rowDetailResolvedCellValues.isEmpty)
    }

    func testOpeningPanelLeavesBrowseControlsUntouched() async {
        let fixture = await makeFixture()
        let requestBeforePanel = fixture.viewModel.activeBrowseRequest
        let filterRowsBefore = fixture.viewModel.filterRows

        fixture.viewModel.openRowDetail(at: 0)
        await settle()

        XCTAssertEqual(fixture.viewModel.activeBrowseRequest, requestBeforePanel)
        XCTAssertEqual(fixture.viewModel.filterRows, filterRowsBefore)
        XCTAssertEqual(fixture.viewModel.sortColumn, "")
        XCTAssertEqual(fixture.viewModel.loadedSnapshot?.offset, 0)
    }

    private func settle() async {
        for _ in 0..<10 { await Task.yield() }
    }
}
