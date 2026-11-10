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
    @State private var showsJSONTree = false
    @State private var collapsedJSONPaths: Set<String> = []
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
                if mode == .json, let root = RowDetailJSONDetector.makeTree(from: editorText) {
                    Button(showsJSONTree ? "Editor" : "Tree") { showsJSONTree.toggle() }
                        .accessibilityIdentifier("cell-editor-json-tree-toggle")
                    if showsJSONTree {
                        Button("Expand All") { collapsedJSONPaths.removeAll() }
                        Button("Collapse All") { collapsedJSONPaths = Self.containerPaths(in: root) }
                    }
                }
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

            if showsJSONTree, mode == .json, let root = RowDetailJSONDetector.makeTree(from: editorText) {
                ScrollView { RowDetailJSONNodeView(key: nil, value: root, path: "$", collapsedPaths: $collapsedJSONPaths).padding(18) }
                    .accessibilityIdentifier("cell-editor-json-tree")
            } else {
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
            }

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

    private static func containerPaths(in value: RowDetailJSONValue, path: String = "$") -> Set<String> {
        switch value {
        case .array(let items):
            return Set([path]).union(items.enumerated().reduce(into: Set<String>()) { result, item in
                result.formUnion(containerPaths(in: item.element, path: "\(path)[\(item.offset)]"))
            })
        case .object(let members):
            return Set([path]).union(members.reduce(into: Set<String>()) { result, member in
                result.formUnion(containerPaths(in: member.value, path: "\(path).\(member.key)"))
            })
        default: return []
        }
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

/// Everything the editor's attributes depend on. A pass that matches the last
/// applied key would rewrite identical attributes.
@MainActor
private struct CellEditorStyleKey: Equatable {
    let text: String
    let isJSONMode: Bool
    let scheme: CellEditorColorScheme
    let query: String
}

/// The editor surface pair, resolved as one unit.
///
/// The editor used to paint `NSColor.textBackgroundColor` + `labelColor`.
/// Those are adaptive, but each resolves at its own draw site, and inside the
/// cell-inspector overlay that pairing broke: the modal's near-black card
/// carried an editor well whose background and glyphs came out mismatched
/// (system colors resolved against whatever appearance the AppKit text view
/// saw when SwiftUI assembled the modal). A scheme peels both Theme colors
/// against the *same* concrete appearance at the moment colors are assigned,
/// so background, glyphs, and caret can never mix modes.
/// CellEditorColorSchemeTests pins the pairing with `Theme.contrastRatio`.
@MainActor
struct CellEditorColorScheme: Equatable {
    let background: NSColor
    let foreground: NSColor
    let insertionPoint: NSColor
    let palette: JSONPalette

    /// Concrete colors for one appearance. Token colors are sampled through
    /// the same resolver as the well, so JSON text can never be painted in the
    /// other mode's palette.
    static func resolved(for appearance: NSAppearance) -> CellEditorColorScheme {
        let background = concrete(Theme.sunkenNS, in: appearance)
        let foreground = concrete(Theme.onSunkenNS, in: appearance)
        return CellEditorColorScheme(
            background: background,
            foreground: foreground,
            insertionPoint: foreground,
            palette: JSONPalette.theme.resolved(for: appearance)
        )
    }

    /// Resolves against a view's effective appearance, keeping one resolver
    /// behind make, update, and appearance-change reapplication.
    static func resolved(for view: NSView) -> CellEditorColorScheme {
        resolved(for: view.effectiveAppearance)
    }

    /// Applies the pair wherever the text view exposes it.
    func install(in textView: NSTextView) {
        textView.backgroundColor = background
        textView.textColor = foreground
        textView.insertionPointColor = insertionPoint
    }

    /// AppKit has no direct "resolve against that appearance" call, so the
    /// color is sampled while the appearance is the current drawing one.
    private static func concrete(_ color: NSColor, in appearance: NSAppearance) -> NSColor {
        var sampled: NSColor = color
        appearance.performAsCurrentDrawingAppearance {
            sampled = color.usingColorSpace(.sRGB) ?? color
        }
        return sampled
    }
}

/// One attribute pass over the editor's storage: base typography and glyph
/// color, JSON token colors in JSON mode, then find-match washes on top.
///
/// This has to stay a single pass. When the find pass cleared match washes by
/// removing `.foregroundColor` across the whole storage, every glyph it did
/// not paint lost its color and AppKit fell back to default black on the dark
/// well — legible only after something else happened to reapply the scheme.
@MainActor
enum CellEditorStyling {
    /// Dark match text on a bright wash, matching the grid's find treatment.
    static let matchBackground = NSColor.systemYellow.withAlphaComponent(0.75)
    static let matchForeground = NSColor.black

    static func apply(
        to storage: NSTextStorage,
        text: String,
        isJSONMode: Bool,
        matchRanges: [NSRange],
        scheme: CellEditorColorScheme,
        font: NSFont
    ) {
        apply(
            to: storage,
            text: text,
            tokens: isJSONMode ? JSONHighlighter.tokens(in: text) : nil,
            isJSONMode: isJSONMode,
            matchRanges: matchRanges,
            scheme: scheme,
            font: font
        )
    }

    static func apply(
        to storage: NSTextStorage,
        text: String,
        tokens: [JSONToken]?,
        isJSONMode: Bool,
        matchRanges: [NSRange],
        scheme: CellEditorColorScheme,
        font: NSFont
    ) {
        let entire = NSRange(location: 0, length: storage.length)
        // One dictionary per kind: the key style builds an NSFont, which is
        // far too costly to repeat for every token in a large value.
        var attributesByKind: [JSONToken.Kind: [NSAttributedString.Key: Any]] = [:]
        storage.beginEditing()
        storage.setAttributes(JSONHighlighter.baseAttributes(font: font, foreground: scheme.foreground), range: entire)
        for token in tokens ?? [] where NSMaxRange(token.range) <= storage.length {
            let attributes = attributesByKind[token.kind]
                ?? JSONHighlighter.attributes(for: token.kind, font: font, palette: scheme.palette)
            attributesByKind[token.kind] = attributes
            storage.addAttributes(attributes, range: token.range)
        }
        for range in matchRanges where NSMaxRange(range) <= storage.length {
            storage.addAttributes(
                [.backgroundColor: matchBackground, .foregroundColor: matchForeground],
                range: range
            )
        }
        storage.endEditing()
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
        // embedded in a sheet. Resolve the editor pair against this view's own
        // appearance so the surface, glyphs, and caret always agree, and the
        // recessed Theme well stays visible against the modal's near-black
        // card.
        textView.drawsBackground = true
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
        context.coordinator.applyScheme(to: textView)
        context.coordinator.restyle()
        return scrollView
    }

    func updateNSView(_ scrollView: NSScrollView, context: Context) {
        guard let textView = scrollView.documentView as? FindableNSTextView else { return }
        context.coordinator.parent = self
        textView.onFind = onFind
        textView.onCopyAll = onCopyAll
        textView.isEditable = isEditable
        context.coordinator.applyScheme(to: textView)
        if textView.string != text {
            context.coordinator.installContent(text, in: textView)
        }
        (scrollView as? FindableCellScrollView)?.ensureDocumentFrame()
        context.coordinator.restyleIfSettled()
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
        private var reportedMatchCount: Int?
        private var installedScheme: CellEditorColorScheme?
        private var schemeCache: (appearance: NSAppearance, scheme: CellEditorColorScheme)?
        private var appliedStyle: CellEditorStyleKey?
        private var tokenCacheText: String?
        private var tokenCacheIsJSONMode: Bool?
        private var cachedTokens: [JSONToken]?
        private var pendingRestyleTask: Task<Void, Never>?
        private var isDeferringRestyle = false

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
            cancelDeferredRestyle()
            textView.string = text
            textView.selectAll(nil)
            appliedStyle = nil
        }

        func install(textView: FindableNSTextView) {
            self.textView = textView
            textView.onEffectiveAppearanceChange = { [weak self] in
                // A dark/light switch must not leave the modal with the old
                // pair: re-resolution moves surface, glyphs, and token colors
                // together, the same way make and update do.
                guard let self, let textView = self.textView else { return }
                self.applyScheme(to: textView)
                // Force the pass even when the resolved values are unchanged:
                // whatever moved the appearance may also have rewritten
                // glyph attributes, and one extra pass is cheaper than glyphs
                // left without their color.
                self.appliedStyle = nil
                self.restyle()
            }
            DispatchQueue.main.async { [weak textView] in
                // The sheet's window may not be key yet, so focus is claimed on
                // the next pass rather than during `makeNSView`.
                textView?.window?.makeFirstResponder(textView)
            }
        }

        /// Installs the surface, glyph, and caret colors for the view's current
        /// appearance. `NSText.textColor` rewrites every glyph's attribute, so
        /// re-installing an unchanged scheme would erase the JSON token colors
        /// on every update pass for nothing.
        func applyScheme(to textView: FindableNSTextView) {
            let scheme = scheme(for: textView)
            guard installedScheme != scheme else { return }
            installedScheme = scheme
            scheme.install(in: textView)
            appliedStyle = nil
        }

        private func scheme(for textView: NSTextView) -> CellEditorColorScheme {
            let appearance = textView.effectiveAppearance
            if let schemeCache, schemeCache.appearance === appearance { return schemeCache.scheme }
            let scheme = CellEditorColorScheme.resolved(for: textView)
            schemeCache = (appearance, scheme)
            return scheme
        }

        func textDidChange(_ notification: Notification) {
            guard let textView = notification.object as? NSTextView, textView.string != parent.text else { return }
            parent.text = textView.string
            scheduleDeferredRestyle()
        }

        func restyleIfSettled() {
            guard !isDeferringRestyle else { return }
            restyle()
        }

        /// Base typography, JSON token colors, and find matches in one storage
        /// pass. Skipped when none of its inputs changed, so unrelated SwiftUI
        /// updates stay free.
        func restyle() {
            guard let textView, let storage = textView.textStorage else { return }
            // Marked text (IME composition) must keep its own attributes.
            guard !textView.hasMarkedText() else { return }
            let text = textView.string
            let scheme = scheme(for: textView)
            if tokenCacheText != text || tokenCacheIsJSONMode != parent.isJSONMode {
                tokenCacheText = text
                tokenCacheIsJSONMode = parent.isJSONMode
                cachedTokens = parent.isJSONMode ? JSONHighlighter.tokens(in: text) : nil
            }
            let style = CellEditorStyleKey(
                text: text,
                isJSONMode: parent.isJSONMode,
                scheme: scheme,
                query: parent.query
            )
            guard style != appliedStyle else { return }
            CellEditorStyling.apply(
                to: storage,
                text: text,
                tokens: cachedTokens,
                isJSONMode: parent.isJSONMode,
                matchRanges: matchRanges(in: text, query: parent.query),
                scheme: scheme,
                font: textView.font ?? FindableCellTextView.editorFont
            )
            appliedStyle = style
        }

        private func matchRanges(in text: String, query: String) -> [NSRange] {
            if highlightCache.needsRecompute(query: query, text: text) {
                highlightCache.store(
                    query: query,
                    text: text,
                    ranges: CellEditorSupport.findMatchNSRanges(in: text, query: query)
                )
            }
            return highlightCache.matchRanges
        }

        /// Typing must not restyle the whole value on every keystroke: a large
        /// JSON cell costs tens of milliseconds per pass. Colors settle shortly
        /// after the last edit instead, while glyphs keep the attributes they
        /// already carry.
        private func scheduleDeferredRestyle() {
            isDeferringRestyle = true
            pendingRestyleTask?.cancel()
            pendingRestyleTask = Task { [weak self] in
                try? await Task.sleep(nanoseconds: 120_000_000)
                guard !Task.isCancelled, let self else { return }
                self.isDeferringRestyle = false
                self.restyle()
                self.reportMatchCount()
            }
        }

        private func cancelDeferredRestyle() {
            pendingRestyleTask?.cancel()
            pendingRestyleTask = nil
            isDeferringRestyle = false
        }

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
    var onEffectiveAppearanceChange: (() -> Void)?

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        onEffectiveAppearanceChange?()
    }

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
