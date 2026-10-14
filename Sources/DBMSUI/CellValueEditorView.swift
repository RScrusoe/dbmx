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
    /// Interpreted (local/relative) form of a datetime value for the preview
    /// line. Nil for non-datetime cells.
    let timestampPreview: ((String) -> String?)?
    let onSave: (String, CellValueEditorMode) -> Void
    let onCancel: () -> Void

    @State private var mode: CellValueEditorMode
    @State private var editorText: String
    @State private var findQuery = ""
    @State private var navigationRequest = CellFindNavigationRequest()
    @State private var validationMessage: String?
    @State private var isLoadingFullValue = false
    @State private var fullValueLoadFailed = false
    @State private var hasAutoCopied = false
    @State private var matchCount = 0
    @FocusState private var findFieldFocused: Bool

    init(
        columnName: String,
        value: String,
        readOnly: Bool,
        readOnlyMessage: String? = nil,
        loadFullValue: (@MainActor () async throws -> String)? = nil,
        timestampPreview: ((String) -> String?)? = nil,
        onSave: @escaping (String, CellValueEditorMode) -> Void,
        onCancel: @escaping () -> Void
    ) {
        self.columnName = columnName
        self.readOnly = readOnly
        self.readOnlyMessage = readOnlyMessage
        self.loadFullValue = loadFullValue
        self.timestampPreview = timestampPreview
        self.onSave = onSave
        self.onCancel = onCancel
        let initialMode: CellValueEditorMode = CellEditorSupport.isJSON(value) ? .json : .text
        _mode = State(initialValue: initialMode)
        // Show the value already present in the grid immediately. A large
        // value may be only a bounded preview, but an empty editor is much
        // worse: it hides useful content while the complete-value read is in
        // flight and leaves nothing to inspect if that read fails. The shown
        // text and the clipboard payload share one definition so they can
        // never diverge.
        _editorText = State(initialValue: CellEditorSupport.editorPayload(for: value))
        _isLoadingFullValue = State(initialValue: loadFullValue != nil)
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
                isJSONMode: mode == .json,
                onFind: { findFieldFocused = true },
                onCopyAll: copyAll,
                onMatchCountChange: { matchCount = $0 }
            )
            .padding(18)
            .accessibilityIdentifier("cell-editor-text")

            if let preview = timestampPreview?(editorText), !preview.isEmpty {
                Text(preview)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 18)
                    .padding(.bottom, 8)
                    .accessibilityIdentifier("cell-editor-timestamp-preview")
            }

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
                Button("Cancel") { onCancel() }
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
            await loadCompleteValueAndAutoCopy()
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
            // Dismiss before handing the value to the async write path. The
            // parent keeps the write alive and reports failures outside the
            // editor, so the modal never looks blocked on network latency.
            onCancel()
            onSave(editorText, .text)
        case .json:
            guard CellEditorSupport.isJSON(editorText) else {
                validationMessage = "Fix the JSON before saving, or switch to Text to save the raw value."
                return
            }
            let compact = CellEditorSupport.compactJSONForSave(editorText)
            validationMessage = nil
            onCancel()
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

    /// Loads the complete value when the grid supplied a bounded preview, then
    /// puts the settled value on the clipboard.
    ///
    /// The copy waits for the read because a preview is a *prefix* of a large
    /// value: copying it would look like a successful copy of a value that is
    /// silently incomplete. Cancellation returns before copying, since a
    /// cancelled read also leaves the preview on screen.
    private func loadCompleteValueAndAutoCopy() async {
        if let loadFullValue {
            isLoadingFullValue = true
            defer { isLoadingFullValue = false }
            do {
                let completeValue = try await loadFullValue()
                guard !Task.isCancelled else { return }
                installCompleteValue(completeValue)
            } catch is CancellationError {
                return
            } catch {
                fullValueLoadFailed = true
                validationMessage = (error as? LocalizedError)?.errorDescription
                    ?? "The complete cell value could not be loaded. Refresh the table and try again."
            }
        }
        autoCopyIfNeeded()
    }

    private func installCompleteValue(_ completeValue: String) {
        let completeMode: CellValueEditorMode = CellEditorSupport.isJSON(completeValue) ? .json : .text
        // Install the full text before changing the segmented control so
        // the mode-change handler never validates the old bounded preview
        // as though it were the complete value.
        editorText = CellEditorSupport.editorPayload(for: completeValue)
        mode = completeMode
        validationMessage = nil
    }

    /// Mirrors the editor's select-all onto the clipboard, so a paste works
    /// without a keystroke. Runs once, after the editor has settled.
    private func autoCopyIfNeeded() {
        let decision = CellEditorSupport.autoCopyDecision(
            displayedText: editorText,
            completeValueLoadFailed: fullValueLoadFailed,
            hasAlreadyCopied: hasAutoCopied
        )
        guard case let .copy(payload) = decision else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(payload, forType: .string)
        hasAutoCopied = true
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

/// Memo for the find-highlight pass. Rescanning megabyte editor text and
/// rewriting storage attributes on every SwiftUI update is wasted work when
/// neither the text nor the query changed; this decides when a recompute is
/// genuinely needed and keeps the match ranges navigation reuses.
@MainActor
struct CellFindHighlightCache: Equatable {
    private(set) var lastQuery: String?
    private(set) var lastText: String?
    private(set) var matchRanges: [NSRange] = []

    func needsRecompute(query: String, text: String) -> Bool {
        query != lastQuery || text != lastText
    }

    mutating func store(query: String, text: String, ranges: [NSRange]) {
        lastQuery = query
        lastText = text
        matchRanges = ranges
    }
}

/// AppKit text storage gives us native selection, editing, and the ability to
/// paint all find matches at once. It also makes Command-F reliable while the
/// cursor is inside a large JSON/text value.
@MainActor
private struct FindableCellTextView: NSViewRepresentable {
    private static let editorFont = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)

    @Binding var text: String
    let query: String
    let navigationRequest: CellFindNavigationRequest
    let isEditable: Bool
    let isJSONMode: Bool
    let onFind: () -> Void
    let onCopyAll: () -> Void
    let onMatchCountChange: (Int) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeNSView(context: Context) -> NSScrollView {
        let textView = FindableNSTextView(frame: .zero)
        textView.delegate = context.coordinator
        textView.isEditable = isEditable
        textView.isSelectable = true
        textView.isRichText = false
        textView.allowsUndo = true
        textView.usesFindPanel = true
        // NSTextView does not reliably inherit the SwiftUI color scheme when
        // embedded in a sheet. Set adaptive colors explicitly so real cell
        // content is visible on the dark inspector background.
        textView.drawsBackground = true
        textView.backgroundColor = NSColor.textBackgroundColor
        textView.textColor = NSColor.labelColor
        textView.insertionPointColor = NSColor.labelColor
        textView.font = Self.editorFont
        textView.textContainerInset = NSSize(width: 8, height: 8)
        context.coordinator.installContent(text, in: textView)
        textView.onFind = onFind
        textView.onCopyAll = onCopyAll

        let scrollView = FindableCellScrollView()
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = true
        scrollView.autohidesScrollers = true
        scrollView.borderType = .bezelBorder
        scrollView.drawsBackground = true
        scrollView.documentView = textView
        // NSTextView starts with a zero frame when it is created for an
        // NSScrollView. Give the document an initial visible frame; the
        // scroll-view subclass also repairs it after SwiftUI supplies the
        // final sheet size.
        textView.minSize = NSSize(width: 0, height: 0)
        textView.maxSize = NSSize(
            width: CGFloat.greatestFiniteMagnitude,
            height: CGFloat.greatestFiniteMagnitude
        )
        textView.isVerticallyResizable = true
        textView.isHorizontallyResizable = false
        textView.autoresizingMask = [.width]
        textView.textContainer?.widthTracksTextView = true
        textView.frame = NSRect(
            origin: .zero,
            size: NSSize(
                width: max(scrollView.contentSize.width, 1),
                height: max(scrollView.contentSize.height, 1)
            )
        )
        context.coordinator.install(textView: textView)
        return scrollView
    }

    func updateNSView(_ scrollView: NSScrollView, context: Context) {
        guard let textView = scrollView.documentView as? FindableNSTextView else { return }
        context.coordinator.parent = self
        textView.onFind = onFind
        textView.onCopyAll = onCopyAll
        textView.isEditable = isEditable
        textView.insertionPointColor = NSColor.labelColor
        if textView.string != text {
            context.coordinator.installContent(text, in: textView)
        }
        // JSON recoloring must precede the find pass: applying it resets all
        // storage attributes, so match painting afterwards restores the yellow.
        context.coordinator.applySyntaxHighlighting()
        (scrollView as? FindableCellScrollView)?.ensureDocumentFrame()
        context.coordinator.highlight(query: query)
        context.coordinator.reportMatchCount()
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
        var highlightCache = CellFindHighlightCache()
        private var highlightedText: String?
        private var reportedMatchCount: Int?

        init(_ parent: FindableCellTextView) { self.parent = parent }

        /// Replaces the editor's content from the model and selects all of it.
        ///
        /// Every write here is model-originated — the value on open, the
        /// complete-value read replacing the bounded preview, or a JSON/Text
        /// mode switch reformatting it. The user's own typing never comes
        /// through here; it flows the other way, from `textDidChange` into the
        /// binding. So the useful selection is always the whole value, and
        /// assigning `string` alone would be wrong: it collapses the selection
        /// to the insertion point, which is why a large cell opened without
        /// its contents selected — the select-all performed when the view was
        /// built was undone the moment the complete value arrived.
        func installContent(_ text: String, in textView: FindableNSTextView) {
            textView.string = text
            textView.selectAll(nil)
        }

        func install(textView: FindableNSTextView) {
            self.textView = textView
            highlightedText = nil
            DispatchQueue.main.async { [weak textView] in
                // The sheet's window may not be key yet, so focus is claimed on
                // the next pass rather than during `makeNSView`.
                textView?.window?.makeFirstResponder(textView)
            }
        }

        func textDidChange(_ notification: Notification) {
            guard let textView = notification.object as? NSTextView, textView.string != parent.text else { return }
            parent.text = textView.string
            applySyntaxHighlighting()
            highlight(query: parent.query)
            reportMatchCount()
        }

        /// The JSON editor is deliberately a plain text box: no syntax
        /// coloring, so the view never reflows or repaints while typing.
        func applySyntaxHighlighting() {
            highlightedText = nil
        }

        func highlight(query: String) {
            guard let textView else { return }
            let text = textView.string
            guard highlightCache.needsRecompute(query: query, text: text) else { return }
            let ranges = CellEditorSupport.findMatchNSRanges(in: text, query: query)
            highlightCache.store(query: query, text: text, ranges: ranges)
            guard let storage = textView.textStorage else { return }
            let fullRange = NSRange(location: 0, length: storage.length)
            storage.beginEditing()
            storage.removeAttribute(.backgroundColor, range: fullRange)
            storage.removeAttribute(.foregroundColor, range: fullRange)
            // Dark text keeps matches legible on the brighter yellow wash.
            for range in ranges {
                storage.addAttribute(.backgroundColor, value: Self.matchBackground, range: range)
                storage.addAttribute(.foregroundColor, value: NSColor.black, range: range)
            }
            storage.endEditing()
        }

        private static let matchBackground = NSColor.systemYellow.withAlphaComponent(0.75)

        func reportMatchCount() {
            let count = highlightCache.matchRanges.count
            guard count != reportedMatchCount ?? -1 else { return }
            reportedMatchCount = count
            // Deferred out of the update pass: writing SwiftUI state from
            // inside updateNSView is undefined behavior and dropped the count,
            // leaving the label at "0 matches" beside live highlights.
            DispatchQueue.main.async { [onMatchCountChange = parent.onMatchCountChange] in
                onMatchCountChange(count)
            }
        }

        func selectMatch(direction: CellFindDirection) {
            guard let textView else { return }
            let ranges = highlightCache.matchRanges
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
private final class FindableCellScrollView: NSScrollView {
    override func layout() {
        super.layout()
        ensureDocumentFrame()
    }

    func ensureDocumentFrame() {
        guard let textView = documentView as? FindableNSTextView else { return }
        let visibleSize = contentView.bounds.size
        guard visibleSize.width > 0, visibleSize.height > 0 else { return }

        var frame = textView.frame
        if frame.width <= 1 || frame.height <= 1 {
            frame.size = visibleSize
            textView.frame = frame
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
