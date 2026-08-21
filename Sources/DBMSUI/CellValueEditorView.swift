import AppKit
import SwiftUI

enum CellValueEditorMode: String, CaseIterable, Identifiable {
    case text
    case json

    var id: String { rawValue }
    var title: String { rawValue == "json" ? "JSON" : "Text" }
}

/// A focused value editor for table cells that cannot be edited comfortably
/// in the one-line grid. The editor deliberately keeps Text and JSON as two
/// different save contracts: Text preserves the editor's raw bytes, while
/// JSON validates and stores compact canonical JSON.
@MainActor
struct CellValueEditorSheet: View {
    let columnName: String
    let readOnly: Bool
    let readOnlyMessage: String?
    let loadFullValue: (@MainActor () async throws -> String)?
    let onSave: (String, CellValueEditorMode) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var mode: CellValueEditorMode
    @State private var editorText: String
    @State private var findQuery = ""
    @State private var navigationRequest = CellFindNavigationRequest()
    @State private var validationMessage: String?
    @State private var isLoadingFullValue = false
    @State private var fullValueLoadFailed = false
    @FocusState private var findFieldFocused: Bool

    init(
        columnName: String,
        value: String,
        readOnly: Bool,
        readOnlyMessage: String? = nil,
        loadFullValue: (@MainActor () async throws -> String)? = nil,
        onSave: @escaping (String, CellValueEditorMode) -> Void
    ) {
        self.columnName = columnName
        self.readOnly = readOnly
        self.readOnlyMessage = readOnlyMessage
        self.loadFullValue = loadFullValue
        self.onSave = onSave
        let initialMode: CellValueEditorMode = CellEditorSupport.isJSON(value) ? .json : .text
        _mode = State(initialValue: initialMode)
        _editorText = State(initialValue: initialMode == .json
            ? CellEditorSupport.prettyPrintedJSON(value) ?? value
            : value)
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(columnName)
                        .font(.headline)
                    Text(isLoadingFullValue
                        ? "Loading complete value…"
                        : (readOnly ? (readOnlyMessage ?? "Read-only inspection") : "Edit cell value"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                if isLoadingFullValue {
                    ProgressView()
                        .controlSize(.small)
                }
                Picker("View", selection: $mode) {
                    ForEach(CellValueEditorMode.allCases) { mode in
                        Text(mode.title).tag(mode)
                    }
                }
                .pickerStyle(.segmented)
                .frame(width: 150)
                .accessibilityIdentifier("cell-editor-mode")
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 14)

            Divider()

            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                TextField("Find in this value", text: $findQuery)
                    .textFieldStyle(.roundedBorder)
                    .focused($findFieldFocused)
                    .onSubmit { navigateFind(direction: .next) }
                    .accessibilityIdentifier("cell-editor-find")
                let matchCount = CellEditorSupport.findMatchCount(in: editorText, query: findQuery)
                Text(findQuery.isEmpty ? "" : "\(matchCount) match\(matchCount == 1 ? "" : "es")")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
                    .frame(minWidth: 64, alignment: .trailing)
                Button { navigateFind(direction: .previous) } label: {
                    Image(systemName: "chevron.up")
                }
                .buttonStyle(.borderless)
                .disabled(findQuery.isEmpty || matchCount == 0)
                .help("Previous match")
                Button { navigateFind(direction: .next) } label: {
                    Image(systemName: "chevron.down")
                }
                .buttonStyle(.borderless)
                .disabled(findQuery.isEmpty || matchCount == 0)
                .help("Next match")
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 10)
            .background(.bar)

            FindableCellTextView(
                text: $editorText,
                query: findQuery,
                navigationRequest: navigationRequest,
                isEditable: !readOnly && !isLoadingFullValue && !fullValueLoadFailed,
                onFind: { findFieldFocused = true },
                onCopyAll: copyAll
            )
            .padding(18)
            .accessibilityIdentifier("cell-editor-text")

            if let validationMessage {
                Label(validationMessage, systemImage: "exclamationmark.triangle")
                    .font(.callout)
                    .foregroundStyle(.orange)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 18)
                    .padding(.bottom, 8)
            }

            Divider()

            HStack {
                if readOnly {
                    Label(readOnlyMessage ?? "Editing is disabled for this read-only connection.", systemImage: "lock")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("Copy All") { copyAll() }
                    .accessibilityIdentifier("cell-editor-copy")
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Save") { save() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(readOnly || isLoadingFullValue || fullValueLoadFailed)
                    .accessibilityIdentifier("cell-editor-save")
            }
            .padding(14)
        }
        .frame(minWidth: 720, minHeight: 480)
        .task {
            await loadCompleteValueIfNeeded()
        }
        .onChange(of: mode) { _, newMode in
            switch newMode {
            case .text:
                // JSON mode is the structured editing surface. Returning to
                // Text exposes the raw, compact representation of the JSON
                // currently in the editor instead of leaving pretty-print
                // indentation in what the user expects to be the DB value.
                editorText = CellEditorSupport.compactJSONForSave(editorText)
                validationMessage = nil
            case .json:
                guard let pretty = CellEditorSupport.prettyPrintedJSON(editorText) else {
                    validationMessage = "This value is not valid JSON. Switch to Text to save it as plain text."
                    mode = .text
                    return
                }
                editorText = pretty
                validationMessage = nil
            }
        }
    }

    private func save() {
        switch mode {
        case .text:
            validationMessage = nil
            onSave(editorText, .text)
        case .json:
            guard CellEditorSupport.isJSON(editorText) else {
                validationMessage = "Fix the JSON before saving, or switch to Text to save the raw value."
                return
            }
            let compact = CellEditorSupport.compactJSONForSave(editorText)
            validationMessage = nil
            onSave(compact, .json)
        }
    }

    private func copyAll() {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(editorText, forType: .string)
    }

    private func navigateFind(direction: CellFindDirection) {
        navigationRequest = CellFindNavigationRequest(direction: direction)
    }

    private func loadCompleteValueIfNeeded() async {
        guard let loadFullValue else { return }
        isLoadingFullValue = true
        defer { isLoadingFullValue = false }
        do {
            let completeValue = try await loadFullValue()
            guard !Task.isCancelled else { return }
            let completeMode: CellValueEditorMode = CellEditorSupport.isJSON(completeValue) ? .json : .text
            mode = completeMode
            editorText = completeMode == .json
                ? CellEditorSupport.prettyPrintedJSON(completeValue) ?? completeValue
                : completeValue
            validationMessage = nil
        } catch is CancellationError {
            return
        } catch {
            fullValueLoadFailed = true
            validationMessage = (error as? LocalizedError)?.errorDescription
                ?? "The complete cell value could not be loaded. Refresh the table and try again."
        }
    }
}

private enum CellFindDirection: Equatable {
    case next
    case previous
}

private struct CellFindNavigationRequest: Equatable {
    let id: Int
    let direction: CellFindDirection

    init(id: Int = 0, direction: CellFindDirection = .next) {
        self.id = id
        self.direction = direction
    }

    init(direction: CellFindDirection) {
        self.init(id: Int.random(in: Int.min...Int.max), direction: direction)
    }
}

/// AppKit text storage gives us native selection, editing, and the ability to
/// paint all find matches at once. It also makes Command-F reliable while the
/// cursor is inside a large JSON/text value.
@MainActor
private struct FindableCellTextView: NSViewRepresentable {
    @Binding var text: String
    let query: String
    let navigationRequest: CellFindNavigationRequest
    let isEditable: Bool
    let onFind: () -> Void
    let onCopyAll: () -> Void

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeNSView(context: Context) -> NSScrollView {
        let textView = FindableNSTextView(frame: .zero)
        textView.delegate = context.coordinator
        textView.isEditable = isEditable
        textView.isSelectable = true
        textView.isRichText = false
        textView.allowsUndo = true
        textView.usesFindPanel = true
        textView.font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
        textView.textContainerInset = NSSize(width: 8, height: 8)
        textView.string = text
        textView.onFind = onFind
        textView.onCopyAll = onCopyAll

        let scrollView = NSScrollView()
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = true
        scrollView.autohidesScrollers = true
        scrollView.borderType = .bezelBorder
        scrollView.documentView = textView
        context.coordinator.install(textView: textView)
        return scrollView
    }

    func updateNSView(_ scrollView: NSScrollView, context: Context) {
        guard let textView = scrollView.documentView as? FindableNSTextView else { return }
        context.coordinator.parent = self
        textView.onFind = onFind
        textView.onCopyAll = onCopyAll
        textView.isEditable = isEditable
        if textView.string != text {
            textView.string = text
        }
        context.coordinator.highlight(query: query)
        if context.coordinator.lastNavigationID != navigationRequest.id, !query.isEmpty {
            context.coordinator.lastNavigationID = navigationRequest.id
            context.coordinator.selectMatch(direction: navigationRequest.direction)
        }
    }

    @MainActor
    final class Coordinator: NSObject, NSTextViewDelegate {
        var parent: FindableCellTextView
        private weak var textView: FindableNSTextView?
        var lastNavigationID = 0
        private var selectedAllOnFirstInstall = false

        init(_ parent: FindableCellTextView) { self.parent = parent }

        func install(textView: FindableNSTextView) {
            self.textView = textView
            DispatchQueue.main.async { [weak self, weak textView] in
                guard let self, let textView, !self.selectedAllOnFirstInstall else { return }
                self.selectedAllOnFirstInstall = true
                textView.window?.makeFirstResponder(textView)
                textView.selectAll(nil)
            }
        }

        func textDidChange(_ notification: Notification) {
            guard let textView = notification.object as? NSTextView, textView.string != parent.text else { return }
            parent.text = textView.string
        }

        func highlight(query: String) {
            guard let textView else { return }
            guard let storage = textView.textStorage else { return }
            let fullRange = NSRange(location: 0, length: storage.length)
            storage.beginEditing()
            storage.removeAttribute(.backgroundColor, range: fullRange)
            if !query.isEmpty {
                for range in CellEditorSupport.findMatchNSRanges(in: textView.string, query: query) {
                    storage.addAttribute(
                        .backgroundColor,
                        value: NSColor.systemYellow.withAlphaComponent(0.45),
                        range: range
                    )
                }
            }
            storage.endEditing()
        }

        func selectMatch(direction: CellFindDirection) {
            guard let textView else { return }
            let ranges = CellEditorSupport.findMatchNSRanges(in: textView.string, query: parent.query)
            guard !ranges.isEmpty else { return }
            let current = textView.selectedRange()
            let nextRange: NSRange?
            switch direction {
            case .next:
                nextRange = ranges.first(where: { $0.location > current.location }) ?? ranges.first
            case .previous:
                nextRange = ranges.last(where: { $0.location < current.location }) ?? ranges.last
            }
            if let nextRange { textView.setSelectedRange(nextRange) }
            textView.scrollRangeToVisible(textView.selectedRange())
        }
    }
}

@MainActor
private final class FindableNSTextView: NSTextView {
    var onFind: (() -> Void)?
    var onCopyAll: (() -> Void)?

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let modifiers = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if modifiers == .command, event.charactersIgnoringModifiers?.lowercased() == "f" {
            onFind?()
            return true
        }
        if modifiers == .command,
           event.charactersIgnoringModifiers?.lowercased() == "c",
           selectedRange().length == 0 {
            onCopyAll?()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}
