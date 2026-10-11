import AppKit
import SwiftUI
import XCTest
@testable import DBMSUI

/// Pins the coordinator change-dedup from the perf commit: one user edit is
/// reported through both `didChangeText` and the text delegate (paste adds a
/// third call), and the coordinator collapses those into a single
/// highlight/completion pass keyed on the text string.
@MainActor
final class SQLEditorChangeDedupTests: XCTestCase {
    private final class TextBox {
        var value: String
        var writes = 0

        init(_ value: String) {
            self.value = value
        }
    }

    private final class FetchBox {
        var count = 0
    }

    private func makeHarness(
        initialText: String = ""
    ) -> (coordinator: SQLEditorView.Coordinator, textView: SQLEditorTextView, text: TextBox, fetches: FetchBox) {
        let text = TextBox(initialText)
        let fetches = FetchBox()
        let binding = Binding<String>(
            get: { text.value },
            set: {
                text.value = $0
                text.writes += 1
            }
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
        return (coordinator, textView, text, fetches)
    }

    /// Places the caret at the end of the current text, mirroring a user who
    /// just typed the last character.
    private func placeCaretAtEnd(_ textView: SQLEditorTextView) {
        textView.setSelectedRange(NSRange(location: (textView.string as NSString).length, length: 0))
    }

    func testDuplicateNotificationsCollapseIntoSingleHighlightPass() {
        let harness = makeHarness()
        harness.textView.string = "SELECT 1"

        // One edit surfaces up to three times (didChangeText + delegate + paste).
        harness.coordinator.handleManualTextChange(harness.textView)
        harness.coordinator.handleManualTextChange(harness.textView)
        harness.coordinator.handleManualTextChange(harness.textView)

        XCTAssertEqual(harness.coordinator.highlightPassCount, 1)
        XCTAssertEqual(harness.text.writes, 1)
        XCTAssertEqual(harness.text.value, "SELECT 1")
        harness.coordinator.shutdown()
    }

    func testApplyHighlightingStampsLastHandledText() {
        let harness = makeHarness()
        harness.textView.string = "SELECT 2"

        // updateNSView applies highlighting directly for programmatic swaps.
        harness.coordinator.applyHighlighting(in: harness.textView)
        XCTAssertEqual(harness.coordinator.highlightPassCount, 1)

        // The same string arriving later as a manual change is a no-op.
        harness.coordinator.handleManualTextChange(harness.textView)
        XCTAssertEqual(harness.coordinator.highlightPassCount, 1)
        XCTAssertEqual(harness.text.writes, 0)
        harness.coordinator.shutdown()
    }

    func testTwoDifferentEditsEachRunOnce() {
        let harness = makeHarness()

        harness.textView.string = "SELECT 1"
        harness.coordinator.handleManualTextChange(harness.textView)
        XCTAssertEqual(harness.coordinator.highlightPassCount, 1)

        harness.textView.string = "SELECT 2"
        harness.coordinator.handleManualTextChange(harness.textView)
        XCTAssertEqual(harness.coordinator.highlightPassCount, 2)
        XCTAssertEqual(harness.text.writes, 2)
        XCTAssertEqual(harness.text.value, "SELECT 2")
        harness.coordinator.shutdown()
    }

    func testFirstEmptyStringStillRuns() {
        let harness = makeHarness()
        XCTAssertEqual(harness.textView.string, "")

        // lastHandledText starts nil, so the initial empty state is handled.
        harness.coordinator.handleManualTextChange(harness.textView)

        XCTAssertEqual(harness.coordinator.highlightPassCount, 1)
        XCTAssertEqual(harness.text.writes, 1)
        harness.coordinator.shutdown()
    }

    func testDuplicateCallsProduceOneCompletionRequest() async {
        let harness = makeHarness()
        harness.textView.string = "SELECT * FROM users"
        placeCaretAtEnd(harness.textView)
        harness.coordinator.handleManualTextChange(harness.textView)
        harness.coordinator.handleManualTextChange(harness.textView)

        // The debounced task sleeps 120 ms before fetching.
        try? await Task.sleep(for: .milliseconds(250))
        XCTAssertEqual(harness.fetches.count, 1)
        harness.coordinator.shutdown()
    }

    func testDifferentEditsProduceSeparateCompletionRequests() async {
        let harness = makeHarness()
        harness.textView.string = "SELECT 1"
        placeCaretAtEnd(harness.textView)
        harness.coordinator.handleManualTextChange(harness.textView)
        try? await Task.sleep(for: .milliseconds(250))

        harness.textView.string = "SELECT 2"
        placeCaretAtEnd(harness.textView)
        harness.coordinator.handleManualTextChange(harness.textView)
        try? await Task.sleep(for: .milliseconds(250))

        XCTAssertEqual(harness.fetches.count, 2)
        harness.coordinator.shutdown()
    }

    func testShutdownCancelsPendingCompletionWork() async {
        let harness = makeHarness()
        harness.textView.string = "SELECT 1"
        placeCaretAtEnd(harness.textView)
        harness.coordinator.handleManualTextChange(harness.textView)
        harness.coordinator.shutdown()

        try? await Task.sleep(for: .milliseconds(250))
        XCTAssertEqual(harness.fetches.count, 0)
    }
}
