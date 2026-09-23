@testable import DBMSUI
import DBMSFFI
import XCTest

/// Guards the filter-typing fast path: keystrokes accumulate in local draft
/// state without publishing, commits flush exact texts once, and the sidebar
/// list skips renders unless its compared inputs change. These are pure
/// value-semantic tests that run in milliseconds; the hosted render benchmark
/// that motivated them is deliberately not part of the suite.
final class FilterTypingPerfTests: XCTestCase {
    private func filterRow(value: String = "", secondValue: String = "") -> ExplorerFilterRow {
        ExplorerFilterRow(
            isEnabled: true,
            column: "email",
            operator: .contains,
            value: value,
            secondValue: secondValue
        )
    }

    func testDraftDisplaysCommittedUntilEdited() {
        var draft = FilterRowTextDraft()
        XCTAssertFalse(draft.isEditing)
        XCTAssertEqual(draft.displayValue(committed: "old"), "old")
        XCTAssertEqual(draft.displaySecondValue(committed: "s"), "s")

        draft.value = "new"
        XCTAssertTrue(draft.isEditing)
        XCTAssertEqual(draft.displayValue(committed: "old"), "new")
    }

    func testTakeCommitWithoutChangesReturnsNilAndClears() {
        var draft = FilterRowTextDraft()
        XCTAssertNil(draft.takeCommit(row: filterRow(value: "a")))
        XCTAssertFalse(draft.isEditing)

        draft.value = "a"
        XCTAssertNil(
            draft.takeCommit(row: filterRow(value: "a")),
            "retyping the committed text must not flush"
        )
        XCTAssertFalse(draft.isEditing)
    }

    func testTakeCommitFlushesChangedTextsOnce() {
        var draft = FilterRowTextDraft()
        draft.value = "typed"
        draft.secondValue = "second"
        let row = filterRow(value: "", secondValue: "")

        let commit = try? XCTUnwrap(draft.takeCommit(row: row))
        XCTAssertEqual(commit?.value, "typed")
        XCTAssertEqual(commit?.secondValue, "second")
        XCTAssertFalse(draft.isEditing)
        XCTAssertNil(draft.takeCommit(row: row), "a commit echo must not replay")
    }

    func testCommittedChangeDiscardsStaleDraft() {
        // The view clears drafts when the committed row changes underneath
        // (column reset, Apply reinstall); the draft must not resurrect.
        var draft = FilterRowTextDraft()
        draft.value = "stale"
        draft.value = nil
        XCTAssertEqual(draft.displayValue(committed: ""), "")
    }

    private func listInputs(
        tables: [ExplorerTable]? = nil,
        recent: [ExplorerTable] = [],
        selectedID: String? = "db.users",
        highlightedID: String? = nil,
        focused: Bool = false
    ) -> TableSidebarListInputs {
        let database = ExplorerDatabase(profileID: "p", name: "db")
        let all = tables ?? (0..<3).map { ExplorerTable(database: database, name: "t\($0)") }
        return TableSidebarListInputs(
            filteredTables: all,
            recentTables: recent,
            selectedTableID: selectedID,
            highlightedTableID: highlightedID,
            isListFocused: focused
        )
    }

    func testIdenticalListInputsCompareEqual() {
        XCTAssertEqual(listInputs(), listInputs())
    }

    func testEveryComparedInputFlipsListEquality() {
        let database = ExplorerDatabase(profileID: "p", name: "db")
        let base = listInputs()
        XCTAssertNotEqual(base, listInputs(tables: [ExplorerTable(database: database, name: "other")]))
        XCTAssertNotEqual(base, listInputs(recent: [ExplorerTable(database: database, name: "t0")]))
        XCTAssertNotEqual(base, listInputs(selectedID: "db.t1"))
        XCTAssertNotEqual(base, listInputs(highlightedID: "db.t0"))
        XCTAssertNotEqual(base, listInputs(focused: true))
    }
}
