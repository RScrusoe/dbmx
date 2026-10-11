import AppKit
import DBMSFFI
import SwiftUI
import XCTest
@testable import DBMSUI

/// Pins the competitor-style completion manners: the popup only appears
/// while typing a word or after a dot (never on whitespace/punctuation),
/// Tab accepts, Enter accepts only after ↑↓ navigation (so Enter keeps
/// meaning "new line"), arrows fall through at the list edges, and
/// Ctrl+Space invokes manually past the gate.
@MainActor
final class SQLCompletionTriggerTests: XCTestCase {
    private final class TextBox {
        var value: String
        init(_ value: String) { self.value = value }
    }

    private final class FetchBox {
        var count = 0
    }

    private func makeHarness() -> (
        coordinator: SQLEditorView.Coordinator, textView: SQLEditorTextView, fetches: FetchBox
    ) {
        let text = TextBox("")
        let fetches = FetchBox()
        let binding = Binding<String>(
            get: { text.value },
            set: { text.value = $0 }
        )
        let view = SQLEditorView(
            text: binding,
            onRunQuery: {},
            fetchCompletions: { _, _ in
                fetches.count += 1
                return []
            },
            onCaretChange: { _ in }
        )
        let coordinator = view.makeCoordinator()
        let textView = SQLEditorTextView(frame: .zero)
        coordinator.textView = textView
        coordinator.completionController = SQLCompletionController()
        return (coordinator, textView, fetches)
    }

    private func type(_ string: String, in textView: SQLEditorTextView, coordinator: SQLEditorView.Coordinator) {
        textView.string = string
        textView.setSelectedRange(NSRange(location: (string as NSString).length, length: 0))
        coordinator.handleManualTextChange(textView)
    }

    private func settle() async {
        try? await Task.sleep(for: .milliseconds(250))
    }

    func testAutoTriggersAfterWordCharacters() async {
        let harness = makeHarness()
        type("SELECT us", in: harness.textView, coordinator: harness.coordinator)
        XCTAssertTrue(harness.coordinator.shouldAutoTrigger(in: harness.textView))
        await settle()
        XCTAssertEqual(harness.fetches.count, 1)
        harness.coordinator.shutdown()
    }

    func testAutoTriggersAfterDot() async {
        let harness = makeHarness()
        type("SELECT u.", in: harness.textView, coordinator: harness.coordinator)
        XCTAssertTrue(harness.coordinator.shouldAutoTrigger(in: harness.textView))
        await settle()
        XCTAssertEqual(harness.fetches.count, 1)
        harness.coordinator.shutdown()
    }

    func testAutoStaysQuietOnWhitespace() async {
        let harness = makeHarness()
        type("SELECT ", in: harness.textView, coordinator: harness.coordinator)
        XCTAssertFalse(harness.coordinator.shouldAutoTrigger(in: harness.textView))
        await settle()
        XCTAssertEqual(
            harness.fetches.count, 0,
            "A trailing space must not fetch: the full keyword dump was the popup flood."
        )
        harness.coordinator.shutdown()
    }

    func testAutoStaysQuietOnPunctuationAndEmptyText() async {
        let harness = makeHarness()
        for text in ["", "SELECT * FROM users;", "SELECT COUNT(", "SELECT 1, "] {
            type(text, in: harness.textView, coordinator: harness.coordinator)
            XCTAssertFalse(
                harness.coordinator.shouldAutoTrigger(in: harness.textView),
                "expected no trigger after: \(text.isEmpty ? "<empty>" : text)"
            )
        }
        await settle()
        XCTAssertEqual(harness.fetches.count, 0)
        harness.coordinator.shutdown()
    }

    func testManualInvocationBypassesTheGate() async {
        let harness = makeHarness()
        type("SELECT ", in: harness.textView, coordinator: harness.coordinator)
        harness.coordinator.requestManualCompletion()
        await settle()
        XCTAssertEqual(
            harness.fetches.count, 1,
            "Ctrl+Space must fetch even where auto stays quiet (FROM-table listing)."
        )
        harness.coordinator.shutdown()
    }

    func testTabAcceptsButEnterNeedsExplicitNavigation() {
        XCTAssertTrue(SQLCompletionTriggerChecks.tabAccepts)
        XCTAssertFalse(SQLCompletionTriggerChecks.enterAcceptsWithoutNavigation)
        XCTAssertTrue(SQLCompletionTriggerChecks.enterAcceptsAfterNavigation)
        XCTAssertFalse(SQLCompletionTriggerChecks.enterAcceptsWhenHidden)
    }

    func testKeyMatrix() {
        // Tab accepts whenever the popup is up; Enter only after ↑↓ picked a
        // row, so Enter while typing still inserts a newline.
        XCTAssertTrue(SQLEditorView.Coordinator.tabAcceptsSuggestion(popupVisible: true))
        XCTAssertFalse(SQLEditorView.Coordinator.tabAcceptsSuggestion(popupVisible: false))
        XCTAssertTrue(SQLEditorView.Coordinator.enterAcceptsSuggestion(
            popupVisible: true, hasExplicitSelection: true
        ))
        XCTAssertFalse(SQLEditorView.Coordinator.enterAcceptsSuggestion(
            popupVisible: true, hasExplicitSelection: false
        ))
        XCTAssertFalse(SQLEditorView.Coordinator.enterAcceptsSuggestion(
            popupVisible: false, hasExplicitSelection: true
        ))
    }

    func testClampedSelectionRejectsEdges() {
        let controller = SQLCompletionController()
        controller.update(items: [
            ExplorerSQLCompletion(kind: .keyword, label: "SELECT", detail: "keyword"),
            ExplorerSQLCompletion(kind: .keyword, label: "FROM", detail: "keyword"),
        ])
        XCTAssertEqual(controller.clampedSelection(after: 1), 1)
        XCTAssertNil(
            controller.clampedSelection(after: -1),
            "Moving above the first row must fail so the caret moves instead."
        )
        controller.update(items: [
            ExplorerSQLCompletion(kind: .keyword, label: "ONLY", detail: "keyword"),
        ])
        XCTAssertNil(controller.clampedSelection(after: 1))
        XCTAssertNil(controller.clampedSelection(after: -1))
        controller.hide()
        XCTAssertNil(controller.clampedSelection(after: 1))
    }

    func testDoubleClickAcceptsSelection() {
        let controller = SQLCompletionController()
        XCTAssertNotNil(
            controller.doubleClickAction,
            "Double-click must accept like DataGrip; a missing action regresses to click-only."
        )
        var accepted: ExplorerSQLCompletion?
        controller.onAccept = { accepted = $0 }
        controller.update(items: [
            ExplorerSQLCompletion(kind: .table, label: "users", detail: "table"),
        ])
        controller.handleDoubleClick(nil)
        XCTAssertEqual(accepted?.label, "users")
    }
}

/// Indirect assertions over the key matrix so the documented contract reads
/// next to the behavior names reviewers look for.
private enum SQLCompletionTriggerChecks {
    static var tabAccepts: Bool {
        SQLEditorView.Coordinator.tabAcceptsSuggestion(popupVisible: true)
    }

    static var enterAcceptsWithoutNavigation: Bool {
        SQLEditorView.Coordinator.enterAcceptsSuggestion(
            popupVisible: true, hasExplicitSelection: false
        )
    }

    static var enterAcceptsAfterNavigation: Bool {
        SQLEditorView.Coordinator.enterAcceptsSuggestion(
            popupVisible: true, hasExplicitSelection: true
        )
    }

    static var enterAcceptsWhenHidden: Bool {
        SQLEditorView.Coordinator.enterAcceptsSuggestion(
            popupVisible: false, hasExplicitSelection: true
        )
    }
}
