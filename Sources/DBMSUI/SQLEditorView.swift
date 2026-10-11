import AppKit
import DBMSFFI
import SwiftUI

/// The query editor's text view. Owns syntax highlighting on every edit and
/// routes completion/keyboard events to the hosting coordinator.
@MainActor
final class SQLEditorTextView: NSTextView {
    var onTextChange: (() -> Void)?
    var onRunQuery: (() -> Void)?
    /// Returns true when the key was consumed by the completion UI.
    var completionKeyHandler: ((NSEvent) -> Bool)?

    override func keyDown(with event: NSEvent) {
        if event.modifierFlags.contains(.command),
           event.keyCode == 36 || event.charactersIgnoringModifiers == "\r" {
            onRunQuery?()
            return
        }
        if completionKeyHandler?(event) == true { return }
        super.keyDown(with: event)
    }

    override func paste(_ sender: Any?) {
        super.paste(sender)
        onTextChange?()
    }

    override func didChangeText() {
        super.didChangeText()
        onTextChange?()
        needsDisplay = true
    }

    override func setSelectedRanges(_ ranges: [NSValue], affinity: NSSelectionAffinity, stillSelecting flag: Bool) {
        super.setSelectedRanges(ranges, affinity: affinity, stillSelecting: flag)
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        Theme.sunkenNS.setFill()
        dirtyRect.fill()
        drawCurrentLineHighlight()
        super.draw(dirtyRect)
    }

    private static var cachedLineFill: (accent: NSColor, fill: NSColor)?

    /// The band repaints on every caret move and scroll; the tinted color is
    /// derived once per accent instance instead of once per draw.
    private static func currentLineFill(for accent: NSColor) -> NSColor {
        if let cached = cachedLineFill, cached.accent === accent { return cached.fill }
        let fill = accent.withAlphaComponent(0.09)
        cachedLineFill = (accent, fill)
        return fill
    }

    /// Paints behind the glyphs from draw(_:) instead of using a text
    /// attribute so the highlighter's setAttributes sweep can never drop it.
    private func drawCurrentLineHighlight() {
        guard let layoutManager else { return }
        let glyphRange = layoutManager.glyphRange(
            forCharacterRange: selectedRange(),
            actualCharacterRange: nil
        )
        let lineRect: NSRect
        if layoutManager.isValidGlyphIndex(glyphRange.location) {
            lineRect = layoutManager.lineFragmentRect(forGlyphAt: glyphRange.location, effectiveRange: nil)
        } else if layoutManager.extraLineFragmentTextContainer != nil {
            lineRect = layoutManager.extraLineFragmentRect
        } else {
            return
        }
        let bandRect = NSRect(
            x: 0,
            y: lineRect.minY + textContainerInset.height,
            width: max(bounds.width, 1),
            height: lineRect.height
        )
        Self.currentLineFill(for: Theme.accentNS).setFill()
        bandRect.fill()
    }
}

/// Line-number ruler for the query editor. NSScrollView repaints rulers while
/// scrolling; these observers cover edits and frame changes that no scroll
/// event announces (including programmatic text swaps that bypass delegates).
@MainActor
final class SQLGutterRulerView: NSRulerView {
    private weak var textView: NSTextView?

    private static let rightPadding: CGFloat = 7
    private static let newline: unichar = Character("\n").utf16.first ?? 0
    private static let numberAttributes: [NSAttributedString.Key: Any] = [
        .font: NSFont.monospacedDigitSystemFont(ofSize: 10, weight: .regular),
        .foregroundColor: NSColor.tertiaryLabelColor,
    ]

    init(textView: NSTextView) {
        self.textView = textView
        super.init(scrollView: nil, orientation: .verticalRuler)
        ruleThickness = 40
        textView.postsFrameChangedNotifications = true
        let center = NotificationCenter.default
        center.addObserver(
            self,
            selector: #selector(handleContentChange),
            name: NSText.didChangeNotification,
            object: textView
        )
        center.addObserver(
            self,
            selector: #selector(handleContentChange),
            name: NSView.frameDidChangeNotification,
            object: textView
        )
    }

    required init(coder: NSCoder) {
        self.textView = nil
        super.init(coder: coder)
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    @objc private func handleContentChange() {
        needsDisplay = true
    }

    override func drawHashMarksAndLabels(in rect: NSRect) {
        guard let scrollView, let textView,
              let layoutManager = textView.layoutManager,
              let container = textView.textContainer else { return }

        Theme.sunkenNS.setFill()
        bounds.fill()
        Theme.hairlineNS.setFill()
        NSRect(x: bounds.maxX - 1, y: bounds.minY, width: 1, height: bounds.height).fill()

        let text = textView.string as NSString
        guard text.length > 0 else { return }

        let visibleRect = scrollView.contentView.bounds
        let visibleGlyphs = layoutManager.glyphRange(forBoundingRect: visibleRect, in: container)
        let firstVisibleCharacter = min(
            layoutManager.characterIndexForGlyph(at: visibleGlyphs.location),
            text.length
        )

        var lineNumber = 1
        for position in 0..<firstVisibleCharacter where text.character(at: position) == Self.newline {
            lineNumber += 1
        }

        // Walk one number per logical line; wrapped fragments share their
        // line's number because only hard breaks advance the counter.
        var lineStart = 0
        var lineEnd = 0
        text.getLineStart(&lineStart, end: &lineEnd, contentsEnd: nil, for: NSRange(location: firstVisibleCharacter, length: 0))
        while true {
            let glyphIndex = layoutManager.glyphIndexForCharacter(at: lineStart)
            guard layoutManager.isValidGlyphIndex(glyphIndex) else { break }
            let fragment = layoutManager.lineFragmentRect(forGlyphAt: glyphIndex, effectiveRange: nil)
            let y = fragment.minY + textView.textContainerInset.height
            if y > visibleRect.maxY { break }
            if y >= visibleRect.minY - fragment.height {
                let label = "\(lineNumber)" as NSString
                let labelSize = label.size(withAttributes: Self.numberAttributes)
                label.draw(
                    at: NSPoint(
                        x: ruleThickness - labelSize.width - Self.rightPadding,
                        y: y + (fragment.height - labelSize.height) / 2
                    ),
                    withAttributes: Self.numberAttributes
                )
            }
            if lineEnd >= text.length { break }
            text.getLineStart(&lineStart, end: &lineEnd, contentsEnd: nil, for: NSRange(location: lineEnd, length: 0))
            lineNumber += 1
        }
    }
}

/// Caret-anchored suggestion list. A nonactivating panel keeps editor focus
/// while arrow keys, Enter/Tab, and Escape drive selection.
@MainActor
final class SQLCompletionController: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    private let panel: NSPanel
    private let scrollView: NSScrollView
    private let tableView: NSTableView
    private var selectedIndex = 0
    private(set) var items: [ExplorerSQLCompletion] = []
    /// The editor window the panel is attached to. Child windows hide,
    /// miniaturize, and move together with their parent, so suggestions can
    /// never be stranded on the desktop.
    private weak var attachedParent: NSWindow?
    var onAccept: ((ExplorerSQLCompletion) -> Void)?

    override init() {
        panel = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: 320, height: 180),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.level = .floating
        // The panel must vanish with the app: switching apps, hiding, or
        // minimizing previously stranded it on the desktop forever.
        panel.hidesOnDeactivate = true

        tableView = NSTableView()
        tableView.headerView = nil
        tableView.rowHeight = 22
        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("suggestion"))
        column.width = 300
        tableView.addTableColumn(column)
        tableView.dataSource = nil
        tableView.delegate = nil

        scrollView = NSScrollView()
        scrollView.documentView = tableView
        scrollView.hasVerticalScroller = true
        scrollView.drawsBackground = true
        scrollView.backgroundColor = Theme.sunkenNS
        scrollView.wantsLayer = true
        scrollView.layer?.cornerRadius = 6
        scrollView.layer?.borderWidth = 1
        scrollView.layer?.borderColor = Theme.hairlineNS.cgColor

        panel.contentView = scrollView
        super.init()
        tableView.dataSource = self
        tableView.delegate = self
        // Double-click accepts like DataGrip; the coordinator owns insertion.
        tableView.target = self
        tableView.doubleAction = #selector(handleDoubleClick)
        // Belt and braces behind the child-window attachment below: any
        // miniaturize anywhere dismisses stale suggestions outright.
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleParentMiniaturized),
            name: NSWindow.didMiniaturizeNotification,
            object: nil
        )
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    @objc private func handleParentMiniaturized() {
        hide()
    }

    var isVisible: Bool { panel.isVisible }
    /// The row double-click action, exposed so tests pin the DataGrip-style
    /// double-click-to-accept wiring without ordering a panel front.
    var doubleClickAction: Selector? { tableView.doubleAction }
    /// True while the panel hides itself whenever the app deactivates, so a
    /// minimized or hidden app can never strand suggestions on screen.
    var hidesWhenAppDeactivates: Bool { panel.hidesOnDeactivate }

    func show(items: [ExplorerSQLCompletion], anchoredToScreenRect screenRect: NSRect, parent parentWindow: NSWindow?) {
        guard !items.isEmpty else {
            hide()
            return
        }
        update(items: items)
        if let parentWindow, attachedParent !== parentWindow {
            attachedParent?.removeChildWindow(panel)
            parentWindow.addChildWindow(panel, ordered: .above)
            attachedParent = parentWindow
        }
        let screen = NSScreen.screens.first { $0.frame.intersects(screenRect) } ?? NSScreen.main
        if let screen {
            let size = panel.frame.size
            var origin = NSPoint(x: screenRect.origin.x, y: screenRect.minY - size.height - 2)
            origin.x = min(origin.x, screen.visibleFrame.maxX - size.width - 8)
            origin.x = max(origin.x, screen.visibleFrame.minX + 4)
            origin.y = max(origin.y, screen.visibleFrame.minY + 4)
            panel.setFrameOrigin(origin)
        }
        panel.orderFront(nil)
        scrollSelectionIntoView()
    }

    func hide() {
        attachedParent?.removeChildWindow(panel)
        attachedParent = nil
        panel.orderOut(nil)
        items = []
        selectedIndex = 0
    }

    /// Applies a fetched suggestion set without any window operations, so the
    /// selection state stays unit-testable without ordering a panel front.
    func update(items newItems: [ExplorerSQLCompletion]) {
        items = newItems
        selectedIndex = 0
        tableView.reloadData()
    }

    /// Moves the selection by `delta` rows. Returns false when the popup is
    /// hidden or the edge is already reached so the editor keeps the key and
    /// the caret can still move — swallowing arrows at the list edges trapped
    /// keyboard navigation.
    func moveSelection(delta: Int) -> Bool {
        guard isVisible, !items.isEmpty else { return false }
        guard let next = clampedSelection(after: delta) else { return false }
        selectedIndex = next
        tableView.selectRowIndexes(IndexSet(integer: next), byExtendingSelection: false)
        scrollSelectionIntoView()
        return true
    }

    /// The selection index after moving by `delta`, or nil when the move
    /// would leave the list. Pure over the current items so edge behavior is
    /// unit-testable without ordering a panel front.
    func clampedSelection(after delta: Int) -> Int? {
        guard !items.isEmpty else { return nil }
        let next = selectedIndex + delta
        return items.indices.contains(next) ? next : nil
    }

    @objc func handleDoubleClick(_ sender: Any?) {
        guard let accepted = selectedItem() else { return }
        onAccept?(accepted)
    }

    /// The currently selected item regardless of panel visibility. A
    /// double-click can only land on a visible row in production; ignoring
    /// visibility here keeps the wiring unit-testable without ordering a
    /// panel front. Key handling keeps using `accept()` below.
    func selectedItem() -> ExplorerSQLCompletion? {
        guard items.indices.contains(selectedIndex) else { return nil }
        return items[selectedIndex]
    }

    func accept() -> ExplorerSQLCompletion? {
        guard isVisible else { return nil }
        return selectedItem()
    }

    private func scrollSelectionIntoView() {
        guard items.indices.contains(selectedIndex) else { return }
        tableView.scrollRowToVisible(selectedIndex)
    }

    func numberOfRows(in tableView: NSTableView) -> Int { items.count }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard items.indices.contains(row) else { return nil }
        let item = items[row]
        let identifier = NSUserInterfaceItemIdentifier("completion-cell")
        let cell: NSTableCellView
        if let reused = tableView.makeView(withIdentifier: identifier, owner: nil) as? NSTableCellView {
            cell = reused
        } else {
            let text = NSTextField(labelWithString: "")
            text.lineBreakMode = .byTruncatingTail
            cell = NSTableCellView()
            cell.identifier = identifier
            cell.textField = text
            text.translatesAutoresizingMaskIntoConstraints = false
            cell.addSubview(text)
            NSLayoutConstraint.activate([
                text.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 8),
                text.trailingAnchor.constraint(lessThanOrEqualTo: cell.trailingAnchor, constant: -8),
                text.centerYAnchor.constraint(equalTo: cell.centerYAnchor),
            ])
        }
        guard let text = cell.textField else { return nil }
        text.stringValue = item.detail.isEmpty ? item.label : "\(item.label)   \(item.detail)"
        switch item.kind {
        case .keyword: text.textColor = .systemPink
        case .table: text.textColor = .systemBlue
        case .column: text.textColor = .labelColor
        }
        return cell
    }
}

/// SwiftUI wrapper for the SQL editor. The coordinator applies highlighting,
/// requests completions (debounced), and manages the suggestion panel.
public struct SQLEditorView: NSViewRepresentable {
    private enum Keys {
        static let up: UInt16 = 126
        static let down: UInt16 = 125
        static let left: UInt16 = 123
        static let right: UInt16 = 124
        static let tab: UInt16 = 48
        static let enter: UInt16 = 36
        static let escape: UInt16 = 53
        static let space: UInt16 = 49
    }

    @Binding var text: String
    var onRunQuery: () -> Void
    var onCaretChange: (Int) -> Void    /// Reports whether the suggestion panel is on screen so the window's
    /// Escape router can rank it against every other layer. Without this the
    /// panel is invisible to the router and Escape falls through to browse
    /// state the user cannot see.
    var onCompletionVisibilityChange: (Bool) -> Void
    /// Bumped by the router to dismiss the panel. The panel is an `NSPanel`
    /// owned by the coordinator, so the request travels as a token rather than
    /// as a direct call, matching how the grid's scroll requests are driven.
    var completionDismissRequest: Int
    /// Fetches suggestions for the current text and caret. Runs off the main
    /// actor; the result is applied only if the caret has not moved.
    var fetchCompletions: (_ sql: String, _ caretUTF8: Int) async -> [ExplorerSQLCompletion]

    private static let baseAttributes: [NSAttributedString.Key: Any] = [
        .font: NSFont.monospacedSystemFont(ofSize: 13, weight: .regular),
        .foregroundColor: NSColor.labelColor,
    ]

    public init(
        text: Binding<String>,
        onRunQuery: @escaping () -> Void,
        fetchCompletions: @escaping (_ sql: String, _ caretUTF8: Int) async -> [ExplorerSQLCompletion],
        onCaretChange: @escaping (Int) -> Void = { _ in },
        onCompletionVisibilityChange: @escaping (Bool) -> Void = { _ in },
        completionDismissRequest: Int = 0
    ) {
        _text = text
        self.onRunQuery = onRunQuery
        self.fetchCompletions = fetchCompletions
        self.onCaretChange = onCaretChange
        self.onCompletionVisibilityChange = onCompletionVisibilityChange
        self.completionDismissRequest = completionDismissRequest
    }

    public func makeCoordinator() -> Coordinator {
        Coordinator(parent: self)
    }

    public func makeNSView(context: Context) -> NSScrollView {
        let scrollView = NSScrollView()
        scrollView.hasVerticalScroller = true
        scrollView.autohidesScrollers = true
        scrollView.borderType = .noBorder
        scrollView.backgroundColor = Theme.sunkenNS

        let textView = SQLEditorTextView()
        textView.isRichText = false
        textView.allowsUndo = true
        textView.font = Self.baseAttributes[.font] as? NSFont
        textView.isAutomaticQuoteSubstitutionEnabled = false
        textView.isAutomaticDashSubstitutionEnabled = false
        textView.isAutomaticTextReplacementEnabled = false
        // The editor paints its own background so the current-line band can
        // sit underneath the glyphs without touching text attributes.
        textView.drawsBackground = false
        textView.delegate = context.coordinator
        textView.onTextChange = { [weak coordinator = context.coordinator, weak textView] in
            guard let textView else { return }
            coordinator?.handleManualTextChange(textView)
        }
        textView.onRunQuery = { [weak coordinator = context.coordinator] in
            coordinator?.parent.onRunQuery()
        }
        textView.completionKeyHandler = { [weak coordinator = context.coordinator] event in
            coordinator?.handleKey(event) ?? false
        }

        scrollView.documentView = textView
        context.coordinator.textView = textView
        context.coordinator.completionController = SQLCompletionController()
        scrollView.hasVerticalRuler = true
        scrollView.rulersVisible = true
        scrollView.verticalRulerView = SQLGutterRulerView(textView: textView)
        return scrollView
    }

    public func updateNSView(_ scrollView: NSScrollView, context: Context) {
        guard let textView = scrollView.documentView as? SQLEditorTextView else { return }
        context.coordinator.parent = self
        context.coordinator.applyDismissRequest(completionDismissRequest)
        let incoming = text
        if textView.string != incoming {
            textView.string = incoming
            context.coordinator.applyHighlighting(in: textView)
        }
    }

    public static func dismantleNSView(_ scrollView: NSScrollView, coordinator: Coordinator) {
        coordinator.shutdown()
    }

    @MainActor
    public final class Coordinator: NSObject, NSTextViewDelegate {
        weak var textView: SQLEditorTextView?
        var parent: SQLEditorView
        var completionController: SQLCompletionController?
        private var completionTask: Task<Void, Never>?
        private var lastRequestedCaret = -1
        private var lastDismissRequest = 0
        private var reportedVisibility: Bool?
        /// True once the user navigated the visible popup with ↑↓. Enter
        /// accepts only then (Tab always accepts): without this, pressing
        /// Enter for a newline inserts the top suggestion instead.
        private(set) var hasExplicitSelection = false

        /// Applies the window Escape router's dismissal token. Idempotent, so
        /// it is safe to call on every SwiftUI update pass.
        func applyDismissRequest(_ request: Int) {
            guard lastDismissRequest != request else { return }
            lastDismissRequest = request
            completionController?.hide()
            reportVisibility(false)
        }

        public init(parent: SQLEditorView) {
            self.parent = parent
        }

        /// Cancels pending suggestion work and dismisses the suggestion panel
        /// so a torn-down editor leaves nothing floating on screen.
        func shutdown() {
            completionTask?.cancel()
            completionTask = nil
            completionController?.hide()
            reportVisibility(false)
        }

        /// Tells the window's Escape router whether the panel is on screen.
        /// Only reported on change, so the SwiftUI state write it triggers
        /// cannot feed back into another update pass.
        private func reportVisibility(_ visible: Bool) {
            guard reportedVisibility != visible else { return }
            reportedVisibility = visible
            parent.onCompletionVisibilityChange(visible)
        }

        public func textDidChange(_ notification: Notification) {
            guard let textView else { return }
            handleManualTextChange(textView)
        }

        public func textViewDidChangeSelection(_ notification: Notification) {
            guard let textView else { return }
            parent.onCaretChange(textView.selectedRange().location)
            // A pure caret move (click, ←→↑↓ without editing) leaves a stale
            // popup anchored to the old position: dismiss it. Typing also
            // moves the caret but changes the text, so it keeps its panel and
            // lets the debounced fetch re-anchor it.
            if textView.string == lastHandledText, completionController?.isVisible == true {
                completionController?.hide()
                hasExplicitSelection = false
                reportVisibility(false)
            }
        }

        /// NSTextView reports one edit through both `didChangeText` and the
        /// delegate, and paste adds a third call. Highlighting and completion
        /// scheduling depend only on the text, so an already-handled string
        /// is not processed again.
        private var lastHandledText: String?
        private(set) var highlightPassCount = 0

        func handleManualTextChange(_ textView: SQLEditorTextView) {
            let current = textView.string
            if let lastHandledText, lastHandledText == current { return }
            parent.text = current
            applyHighlighting(in: textView)
            scheduleCompletions()
        }

        func applyHighlighting(in textView: SQLEditorTextView) {
            highlightPassCount += 1
            lastHandledText = textView.string
            let tokens = SQLHighlighter.tokens(in: textView.string)
            guard let storage = textView.textStorage else { return }
            SQLHighlighter.apply(tokens, to: storage, base: SQLEditorView.baseAttributes)
        }

        func scheduleCompletions() {
            scheduleCompletions(manual: false)
        }

        /// Explicit invocation from Ctrl+Space. Bypasses the auto-trigger
        /// gate so an empty prefix or a FROM-context still lists everything,
        /// matching DBeaver/DataGrip's manual completion.
        func requestManualCompletion() {
            scheduleCompletions(manual: true)
        }

        /// Whether the caret sits where auto-completion helps: right after a
        /// word character (`SEL|`, `us|`) or a dot (`u.|`). Anything else —
        /// empty text, whitespace, `(`, `;`, operators — hides instead of
        /// flooding the popup with the full keyword dump. Internal so the
        /// trigger rule is unit-testable.
        func shouldAutoTrigger(in textView: SQLEditorTextView) -> Bool {
            let ns = textView.string as NSString
            let location = textView.selectedRange().location
            guard location > 0, location <= ns.length else { return false }
            let previous = ns.character(at: location - 1)
            return isWordChar(previous) || previous == 46 // .
        }

        private func scheduleCompletions(manual: Bool) {
            guard let textView else { return }
            completionTask?.cancel()
            if !manual, !shouldAutoTrigger(in: textView) {
                completionController?.hide()
                hasExplicitSelection = false
                reportVisibility(false)
                return
            }
            let sql = textView.string
            let caret = utf8Caret(of: sql, at: textView.selectedRange().location)
            lastRequestedCaret = caret
            completionTask = Task { [weak self] in
                try? await Task.sleep(nanoseconds: 120_000_000)
                guard !Task.isCancelled else { return }
                let items = await self?.parent.fetchCompletions(sql, caret) ?? []
                guard !Task.isCancelled, let self, let textView = self.textView else { return }
                let currentCaret = self.utf8Caret(
                    of: textView.string,
                    at: textView.selectedRange().location
                )
                // A moved caret or edited text supersedes this response.
                guard currentCaret == caret, textView.string == sql else { return }
                self.present(items: items, in: textView, manual: manual)
            }
        }

        private func present(items: [ExplorerSQLCompletion], in textView: SQLEditorTextView, manual: Bool) {
            guard let controller = completionController else { return }
            // The user may have typed a space or punctuation during the
            // debounce: an auto popup anchored there would show stale,
            // unfiltered results, so it hides. A manual invocation keeps
            // whatever the engine returned.
            guard manual || shouldAutoTrigger(in: textView) else {
                controller.hide()
                hasExplicitSelection = false
                reportVisibility(false)
                return
            }
            guard !items.isEmpty else {
                controller.hide()
                hasExplicitSelection = false
                reportVisibility(false)
                return
            }
            hasExplicitSelection = false
            controller.onAccept = { [weak self] item in
                self?.acceptAndHide(item)
            }
            let caretRange = NSRange(location: textView.selectedRange().location, length: 0)
            let caretRect = textView.firstRect(
                forCharacterRange: caretRange,
                actualRange: nil
            )
            controller.show(items: items, anchoredToScreenRect: caretRect, parent: textView.window)
            reportVisibility(controller.isVisible)
        }

        /// Tab accepts whenever the popup is up; Enter only after the user
        /// picked a row with ↑↓, so Enter keeps meaning "new line" while
        /// typing. Pure and nonisolated so the key matrix is unit-testable
        /// headlessly from any context.
        nonisolated static func tabAcceptsSuggestion(popupVisible: Bool) -> Bool { popupVisible }

        nonisolated static func enterAcceptsSuggestion(popupVisible: Bool, hasExplicitSelection: Bool) -> Bool {
            popupVisible && hasExplicitSelection
        }

        func handleKey(_ event: NSEvent) -> Bool {
            guard let controller = completionController, event.type == .keyDown else { return false }
            // Ctrl+Space invokes completion manually, bypassing the trigger
            // gate — the DBeaver/DataGrip escape hatch when auto stays quiet.
            if event.modifierFlags.contains(.control), event.keyCode == Keys.space {
                requestManualCompletion()
                return true
            }
            switch event.keyCode {
            case Keys.up:
                if controller.moveSelection(delta: -1) {
                    hasExplicitSelection = true
                    return true
                }
                return false
            case Keys.down:
                if controller.moveSelection(delta: 1) {
                    hasExplicitSelection = true
                    return true
                }
                return false
            case Keys.left, Keys.right:
                // A horizontal caret move leaves the popup stale: dismiss and
                // let the editor move the caret.
                if controller.isVisible {
                    controller.hide()
                    hasExplicitSelection = false
                    reportVisibility(false)
                }
                return false
            case Keys.tab:
                guard Self.tabAcceptsSuggestion(popupVisible: controller.isVisible) else { return false }
                if let accepted = controller.accept() {
                    acceptAndHide(accepted)
                    return true
                }
                return false
            case Keys.enter:
                guard Self.enterAcceptsSuggestion(
                    popupVisible: controller.isVisible,
                    hasExplicitSelection: hasExplicitSelection
                ) else { return false }
                if let accepted = controller.accept() {
                    acceptAndHide(accepted)
                    return true
                }
                return false
            case Keys.escape:
                if controller.isVisible {
                    controller.hide()
                    hasExplicitSelection = false
                    reportVisibility(false)
                    return true
                }
                return false
            default:
                return false
            }
        }

        private func acceptAndHide(_ completion: ExplorerSQLCompletion) {
            insert(completion: completion)
            completionController?.hide()
            hasExplicitSelection = false
            reportVisibility(false)
        }

        private func insert(completion: ExplorerSQLCompletion) {
            guard let textView else { return }
            let selected = textView.selectedRange()
            let ns = textView.string as NSString
            var insertLength = selected.length
            var location = selected.location
            // Replace the partial word being typed.
            while location > 0, isWordChar(ns.character(at: location - 1)) {
                location -= 1
                insertLength += 1
            }
            let replacement = completion.label
            let range = NSRange(location: location, length: min(insertLength, ns.length - location))
            textView.insertText(replacement, replacementRange: range)
        }

        private func isWordChar(_ c: unichar) -> Bool {
            (c >= 97 && c <= 122) || (c >= 65 && c <= 90) || (c >= 48 && c <= 57) || c == 95
        }

        func utf8Caret(of text: String, at utf16Location: Int) -> Int {
            let ns = text as NSString
            return ns.substring(to: min(utf16Location, ns.length)).utf8.count
        }
    }
}
