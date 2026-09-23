import XCTest
@testable import DBMSUI
import DBMSFFI

/// Filter-bar interaction safety: toggle promptness (probe for the reported
/// uncheck hang) and filter-row identity stability across revisits.
///
/// Revisits reinstall rows twice (retained snapshot, then session restore).
/// Both installs must not mint fresh row UUIDs when the effective rows are
/// unchanged — the value editor's focus is row-identity bound, so a second
/// install drops keyboard focus and breaks copy → switch table → paste.
@MainActor
final class FilterFocusTests: XCTestCase {
    private func makeViewModel(client: RecentVisitedFakeClient) async -> ExplorerViewModel {
        let viewModel = ExplorerViewModel(client: client)
        await viewModel.loadProfiles()
        viewModel.select(profile: client.profile)
        viewModel.select(database: client.database)
        try? await Task.sleep(for: .milliseconds(50))
        return viewModel
    }

    private func openFirstTable(in viewModel: ExplorerViewModel) async {
        guard let table = viewModel.filteredTables.first else {
            XCTFail("expected a loaded table catalog")
            return
        }
        viewModel.select(table: table)
        try? await Task.sleep(for: .milliseconds(100))
    }

    func testUncheckingSeededRowReturnsPromptly() async {
        let client = RecentVisitedFakeClient()
        let viewModel = await makeViewModel(client: client)
        await openFirstTable(in: viewModel)
        guard viewModel.filterRows.count >= 1 else {
            XCTFail("expected a seeded filter row")
            return
        }

        // Match the reported shape: apply first, then uncheck the row.
        viewModel.applyFilters()
        try? await Task.sleep(for: .milliseconds(100))
        let row = viewModel.filterRows[0]

        viewModel.setFilterRowEnabled(row.id, enabled: false)
        XCTAssertFalse(viewModel.filterRows.first(where: { $0.id == row.id })?.isEnabled ?? true)

        viewModel.setFilterRowEnabled(row.id, enabled: true)
        XCTAssertTrue(viewModel.filterRows.first(where: { $0.id == row.id })?.isEnabled ?? false)

        viewModel.setAllFilterRowsEnabled(false)
        XCTAssertTrue(viewModel.filterRows.allSatisfy { !$0.isEnabled })
    }

    func testRevisitKeepsFilterRowIdentityWhenRequestIsUnchanged() async {
        let client = RecentVisitedFakeClient()
        let viewModel = await makeViewModel(client: client)
        let tables = viewModel.filteredTables
        guard tables.count >= 2 else { XCTFail("expected two tables"); return }

        // Apply a valued filter so the retained request carries rows.
        viewModel.select(table: tables[0])
        try? await Task.sleep(for: .milliseconds(100))
        guard let applied = viewModel.filterRows.first else {
            XCTFail("expected a seeded filter row")
            return
        }
        viewModel.setFilterRowValue(applied.id, value: "1")
        viewModel.applyFilters()
        try? await Task.sleep(for: .milliseconds(100))

        viewModel.select(table: tables[1])
        try? await Task.sleep(for: .milliseconds(100))

        // Revisit: the synchronous retained install runs before this returns.
        viewModel.select(table: tables[0])
        let installedIDs = viewModel.filterRows.map(\.id)
        XCTAssertEqual(installedIDs.count, 1)

        // Let the async session-restore install settle. A second install of
        // identical rows must keep the existing identities so the focused
        // editor (and its keyboard focus) survives the revisit.
        try? await Task.sleep(for: .milliseconds(150))
        XCTAssertEqual(viewModel.filterRows.map(\.id), installedIDs)
        XCTAssertEqual(viewModel.selectedFilterRowID, viewModel.filterRows.first?.id)
        XCTAssertEqual(viewModel.filterRows.first?.value, "1")
    }

    func testRevisitKeepsFocusTargetOnAppliedRow() async {
        let client = RecentVisitedFakeClient()
        let viewModel = await makeViewModel(client: client)
        let tables = viewModel.filteredTables
        guard tables.count >= 2 else { XCTFail("expected two tables"); return }

        viewModel.select(table: tables[0])
        try? await Task.sleep(for: .milliseconds(100))
        guard let seeded = viewModel.filterRows.first else {
            XCTFail("expected a seeded filter row")
            return
        }
        viewModel.setFilterRowValue(seeded.id, value: "7")
        viewModel.applyFilters()
        try? await Task.sleep(for: .milliseconds(100))

        viewModel.select(table: tables[1])
        try? await Task.sleep(for: .milliseconds(100))
        viewModel.select(table: tables[0])
        try? await Task.sleep(for: .milliseconds(150))

        // The applied row stays selected across the switch, so the value
        // editor has a focus target without any extra tap after the switch.
        XCTAssertEqual(viewModel.selectedFilterRowID, viewModel.filterRows.first?.id)
        XCTAssertEqual(viewModel.filterRows.first?.value, "7")
    }
}
