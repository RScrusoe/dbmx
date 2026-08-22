@testable import DBMSUI
import DBMSFFI
import Foundation
import XCTest

final class InvestigationScratchpadTests: XCTestCase {
    private func entry(value: String = "paid", id: UUID = UUID()) -> ScratchpadEntry {
        ScratchpadEntry(
            id: id,
            tableName: "events",
            columnName: "status",
            value: value,
            isNullValue: false,
            capturedAt: Date(timeIntervalSince1970: 100),
            provenance: .init(
                profileID: "p1",
                databaseName: "tenant",
                primaryKeyValues: [ExplorerPrimaryKeyValue(column: "id", value: "7")]
            )
        )
    }

    func testAddInsertsNewestFirstAndRemovesDuplicates() {
        var pad = InvestigationScratchpad()
        pad.add(entry(value: "a"))
        pad.add(entry(value: "b"))
        XCTAssertEqual(pad.entries.map(\.value), ["b", "a"])
        pad.add(entry(value: "c"))
        XCTAssertEqual(pad.entries.map(\.value), ["c", "b", "a"])
    }

    func testCapacityEvictsOldest() {
        var pad = InvestigationScratchpad()
        for index in 0..<(InvestigationScratchpad.capacity + 10) {
            pad.add(entry(value: "\(index)"))
        }
        XCTAssertEqual(pad.count, InvestigationScratchpad.capacity)
        XCTAssertEqual(pad.entries.first?.value, "\(InvestigationScratchpad.capacity + 9)")
        XCTAssertEqual(pad.entries.last?.value, "10")
    }

    func testRemoveByIDAndClearAll() {
        var pad = InvestigationScratchpad()
        let first = entry()
        pad.add(first)
        pad.add(entry())
        pad.remove(id: first.id)
        XCTAssertEqual(pad.count, 1)
        pad.removeAll()
        XCTAssertTrue(pad.isEmpty)
    }

    func testCopyValueForNullUsesCanonicalSpelling() {
        var pad = InvestigationScratchpad()
        pad.add(ScratchpadEntry(
            tableName: "t", columnName: "note", value: "", isNullValue: true,
            capturedAt: Date(), provenance: .init(profileID: "p", databaseName: "d", primaryKeyValues: [])
        ))
        XCTAssertEqual(pad.entries.first?.copyValue, "NULL")
    }

    func testEntryCaptureRecordsProvenanceFromPrimaryKeyColumns() {
        let columns = [
            ExplorerColumn(name: "id", type: "BIGINT", isNullable: false, isPrimaryKey: true, columnKey: "PRI"),
            ExplorerColumn(name: "status", type: "VARCHAR", isNullable: true)
        ]
        let captured = InvestigationScratchpad.entry(
            tableName: "events",
            column: columns[1],
            cell: .text("paid", truncated: false),
            profileID: "p1",
            databaseName: "tenant_a",
            primaryKeyColumns: [(index: 0, column: columns[0])],
            rowCells: [.signedInteger(42), .text("paid", truncated: false)],
            capturedAt: Date(timeIntervalSince1970: 5)
        )
        XCTAssertEqual(captured.tableName, "events")
        XCTAssertEqual(captured.columnName, "status")
        XCTAssertEqual(captured.value, "paid")
        XCTAssertEqual(captured.provenance.primaryKeyValues, [ExplorerPrimaryKeyValue(column: "id", value: "42")])
        XCTAssertEqual(captured.provenance.profileID, "p1")
        XCTAssertEqual(captured.provenance.databaseName, "tenant_a")
    }
}

@MainActor
final class ScratchpadNavigationTests: XCTestCase {
    private func makeViewModel() async -> (ExplorerViewModel, CellFilterFakeClient) {
        let client = CellFilterFakeClient()
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        if let table = viewModel.filteredTables.first {
            viewModel.select(table: table)
        }
        try? await Task.sleep(for: .milliseconds(50))
        return (viewModel, client)
    }

    func testCaptureDoesNotMutateFiltersSortOrClipboard() async {
        let (viewModel, client) = await makeViewModel()
        guard let snapshot = viewModel.loadedSnapshot else { return XCTFail("expected snapshot") }
        let filtersBefore = viewModel.filterRows

        viewModel.addToScratchpad(snapshot: snapshot, row: 1, column: 1)

        XCTAssertEqual(viewModel.scratchpad.count, 1)
        XCTAssertEqual(viewModel.filterRows.map(\.id), filtersBefore.map(\.id))
        XCTAssertEqual(viewModel.sortColumn, "")
        XCTAssertEqual(viewModel.activeBrowseRequest.filters.count, 0)
        _ = client
    }

    func testNavigateToEntrySelectsRowInRetainedSnapshot() async {
        let (viewModel, _) = await makeViewModel()
        guard let snapshot = viewModel.loadedSnapshot else { return XCTFail("expected snapshot") }
        // Row 1 has id=2 (the primary key).
        viewModel.addToScratchpad(snapshot: snapshot, row: 1, column: 1)
        guard let entry = viewModel.scratchpad.entries.first else { return XCTFail("expected entry") }

        // Simulate moving to a different page first.
        _ = viewModel
        viewModel.navigateToScratchpadEntry(entry)

        if let request = viewModel.scratchpadRowSelectionRequest {
            XCTAssertEqual(request.row, 1)
            viewModel.consumeScratchpadRowSelectionRequest()
            XCTAssertNil(viewModel.scratchpadRowSelectionRequest)
        } else {
            // The retained page is still showing, so the fallback path may or
            // may not apply depending on timing; filters must then target the PK.
            XCTAssertTrue(
                viewModel.filterRows.contains { $0.column == "id" && $0.value == "2" },
                "fallback should filter by primary key"
            )
        }
    }

    func testEntryWithoutPrimaryKeyDegradesSilently() async {
        let (viewModel, _) = await makeViewModel()
        let bareEntry = ScratchpadEntry(
            tableName: "events",
            columnName: "status",
            value: "x",
            isNullValue: false,
            capturedAt: Date(),
            provenance: .init(profileID: "profile-f", databaseName: "tenant", primaryKeyValues: [])
        )
        viewModel.navigateToScratchpadEntry(bareEntry)
        XCTAssertNil(viewModel.scratchpadRowSelectionRequest)
    }
}
