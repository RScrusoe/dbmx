import DBMSFFI
import AppKit
import SwiftUI
import UniformTypeIdentifiers

public struct ExplorerCommandActions {
    public let canCreateTab: Bool
    public let canDuplicateTab: Bool
    public let createTab: () -> Void
    public let duplicateTab: () -> Void
    public let closeTab: () -> Void
    public let canCycleTabs: Bool
    public let nextTab: () -> Void
    public let previousTab: () -> Void
    /// Activates a tab by its current left-to-right position. The command
    /// layer supplies zero-based indices so ⌘1 maps to index 0.
    public let selectTab: (Int) -> Void
    public let tabCount: Int
    public let canRefreshTable: Bool
    public let refreshTable: () -> Void
    public let canGoToPreviousTable: Bool
    public let goToPreviousTable: () -> Void
    public let canGoToNextTable: Bool
    public let goToNextTable: () -> Void
    public let toggleScratchpad: () -> Void
    /// Reveals the floating in-page find pill. Disabled without a table.
    public let canFindInGrid: Bool
    public let findInGrid: () -> Void
}

private enum TableDetailMode: String, CaseIterable, Identifiable, Equatable {
    case browse
    case overview
    case query

    var id: String { rawValue }
    var title: String { rawValue.capitalized }
    var systemImage: String {
        switch self {
        case .browse: "tablecells"
        case .overview: "info.circle"
        case .query: "chevron.up.chevron.down"
        }
    }
}

private struct ExplorerCommandActionsKey: FocusedValueKey {
    typealias Value = ExplorerCommandActions
}

private struct ConnectionGroup: Identifiable {
    let name: String
    let profiles: [ExplorerProfile]

    var id: String { name }
}

private struct CompleteExportNotice: Identifiable {
    let id = UUID()
    let title: String
    let message: String
}

/// Isolated in its own `ViewModifier` so the confirmation sheet's closures
/// don't add to `NativeShellView.body`'s already-large modifier chain, which
/// pushes the type checker past its time budget.
private struct WriteConfirmationModifier: ViewModifier {
    @ObservedObject var viewModel: ExplorerViewModel

    func body(content: Content) -> some View {
        content.sheet(item: Binding(
            get: { viewModel.pendingWriteConfirmation },
            set: { if $0 == nil { viewModel.cancelPendingWrite() } }
        )) { pending in
            WriteConfirmationSheet(
                pending: pending,
                onConfirm: { Task { @MainActor in await viewModel.confirmPendingWrite() } },
                onCancel: { viewModel.cancelPendingWrite() }
            )
        }
    }
}

/// Shows the exact SQL, rendered by the engine from the plan it executes.
private struct WriteConfirmationSheet: View {
    let pending: PendingWriteConfirmation
    let onConfirm: () -> Void
    let onCancel: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(pending.title).font(.headline)
            Text("The following SQL will run against \(pending.table.database.name).\(pending.table.name):")
                .foregroundStyle(.secondary)
            ScrollView {
                Text(pending.statements.map { $0 + ";" }.joined(separator: "\n"))
                    .font(.system(.body, design: .monospaced))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(8)
            }
            .frame(minHeight: 80, maxHeight: 320)
            .background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 6))
            Text(pending.expectedRowsSummary).font(.callout).foregroundStyle(.secondary)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel, action: onCancel)
                    .keyboardShortcut(.cancelAction)
                Button("Confirm", role: .destructive, action: onConfirm)
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("write-confirmation-confirm")
            }
        }
        .padding(20)
        .frame(minWidth: 520, idealWidth: 640, maxWidth: 820)
        .accessibilityIdentifier("write-confirmation-sheet")
    }
}

private struct ConnectionStatusBadge: View {
    let status: ExplorerConnectionStatus

    private var tint: Color {
        status == .connected ? .green : .red
    }

    var body: some View {
        HStack(spacing: Theme.Space.xs) {
            Circle()
                .fill(tint)
                .frame(width: 6, height: 6)
            Text(status.rawValue)
        }
        .font(Theme.Typography.captionStrong)
        .foregroundStyle(tint)
        .padding(.horizontal, Theme.Space.xs + 2)
        .padding(.vertical, Theme.Space.xxs)
        .background(tint.opacity(0.14), in: Capsule())
        .accessibilityIdentifier("connection-status-\(status.rawValue)")
    }
}

/// Single sidebar-footer badge for the connection profile's access mode.
/// Access mode belongs to the profile, not to each table, so it appears once
/// beside the connection status instead of on every row.
private struct AccessModeBadge: View {
    let accessMode: ExplorerAccessMode

    private var tint: Color {
        accessMode == .readOnly ? Theme.Status.warning : Theme.Status.info
    }

    var body: some View {
        Text(accessMode.displayName)
            .font(Theme.Typography.captionStrong)
            .foregroundStyle(tint)
            .padding(.horizontal, Theme.Space.xs + 2)
            .padding(.vertical, Theme.Space.xxs)
            .background(tint.opacity(0.14), in: Capsule())
            .accessibilityIdentifier("sidebar-access-mode-\(accessMode.displayName)")
    }
}

/// Compact tab label: the table name (or the full context title when no
/// table is selected yet) stands alone as the primary text, with the
/// profile/database path demoted to a tooltip so the tab strip stays narrow
/// with many tabs open — matching Safari/Xcode-style tab density.
struct ContextTabLabel: Equatable {
    let primary: String
    /// Full "profile · database › table" string shown as the hover tooltip;
    /// nil when it would just repeat `primary` (e.g. no table selected yet).
    let tooltip: String?

    static func resolve(fullTitle: String) -> ContextTabLabel {
        if let separatorRange = fullTitle.range(of: "› ") {
            let tableName = String(fullTitle[separatorRange.upperBound...])
            return ContextTabLabel(primary: tableName, tooltip: fullTitle)
        }
        return ContextTabLabel(primary: fullTitle, tooltip: nil)
    }
}

private struct ContextTabItem: View {
    static let maxWidth: CGFloat = 176
    static let minWidth: CGFloat = 84

    let label: ContextTabLabel
    let isActive: Bool
    let isDropTarget: Bool
    let onSelect: () -> Void
    let onClose: () -> Void

    @State private var isHovered = false

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: "rectangle.on.rectangle")
                .font(.caption2)
                .foregroundStyle(isActive ? Theme.accent : Color.secondary)
            Text(label.primary)
                .font(.caption.weight(isActive ? .medium : .regular))
                .lineLimit(1)
                .truncationMode(.middle)
                .layoutPriority(1)

            Button(action: onClose) {
                Image(systemName: "xmark")
                    .font(.caption2.weight(.semibold))
                    .frame(width: 14, height: 14)
                    .background(
                        isHovered ? Color.primary.opacity(0.1) : .clear,
                        in: Circle()
                    )
            }
            .buttonStyle(.plain)
            .foregroundStyle(.secondary)
            .opacity(isActive || isHovered ? 0.9 : 0)
            .accessibilityLabel("Close \(label.primary)")
        }
        .help(label.tooltip ?? label.primary)
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .frame(minWidth: Self.minWidth, maxWidth: Self.maxWidth, alignment: .leading)
        .background(
            isActive ? Theme.accentWash : (isHovered ? Theme.hoverFill : .clear),
            in: RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous)
        )
        .overlay(alignment: .bottom) {
            Capsule()
                .fill(Theme.accent)
                .frame(height: 2)
                .padding(.horizontal, Theme.Space.s)
                .opacity(isActive ? 1 : 0)
        }
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous)
                .stroke(isDropTarget ? Theme.accent : Color.clear, lineWidth: 1.5)
        }
        .contentShape(Rectangle())
        .onTapGesture(perform: onSelect)
        .accessibilityAddTraits(.isButton)
        .accessibilityAction(.default, onSelect)
        .onHover { hovering in
            guard hovering != isHovered else { return }
            withAnimation(Theme.Motion.quick) { isHovered = hovering }
        }
    }
}

private struct CellInspectorPresentation: Identifiable {
    let id = UUID()
    /// Tab that opened the inspector. State is retained per tab so switching
    /// tabs never closes another tab's modal; only the active tab's modal is
    /// shown, inside that tab's detail container.
    let contextID: UUID
    /// Table shown when the inspector opened. A table switch in the same tab
    /// discards that tab's inspector as stale; other tabs are untouched.
    let tableID: String
    let row: Int
    let column: Int
    let columnName: String
    let value: String
    let readOnly: Bool
    let readOnlyMessage: String?
    let loadFullValue: (@MainActor () async throws -> String)?
    let timestampPreview: ((String) -> String?)?
}

/// Presentation-only state for the auto-reload toolbar menu. Keeping the
/// option list and selection rule separate from the SwiftUI menu makes the
/// user-visible label and its single-selection invariant deterministic to
/// verify without hosting the whole shell.
struct AutoReloadMenuPresentation: Equatable, Sendable {
    struct Option: Equatable, Identifiable, Sendable {
        let interval: AutoRefreshInterval?
        let title: String
        let isSelected: Bool

        var id: String { interval.map { String($0.rawValue) } ?? "off" }
    }

    let label: String
    let options: [Option]

    init(interval: AutoRefreshInterval?) {
        label = "Auto-reload · \(interval?.displayName ?? "Off")"
        let intervals: [AutoRefreshInterval?] = [nil] + AutoRefreshInterval.allCases.map(Optional.some)
        options = intervals.map { option in
            Option(
                interval: option,
                title: option?.displayName ?? "Off",
                isSelected: option == interval
            )
        }
    }
}

/// Presentation-only state for the footer's auto-reload pill. Deliberately
/// stable: the label never changes while waiting (a ring shows the countdown
/// progress), so the status bar doesn't rotate words at the user.
struct AutoReloadPillPresentation: Equatable, Sendable {
    enum State: Equatable, Sendable {
        /// A reload is running right now.
        case reloading
        /// Ticks are held; the associated value names the cause.
        case paused(reason: String)
        /// Waiting for the next tick; 0...1 fraction of the interval elapsed.
        case scheduled(progress: Double)
    }

    let state: State
    /// Static cadence label, e.g. "Every 5s".
    let intervalLabel: String

    var accessibilityValue: String {
        switch state {
        case .reloading: "Reload in progress, \(intervalLabel.lowercased())"
        case let .paused(reason): "Auto-reload paused, \(reason)"
        case .scheduled: "\(intervalLabel), auto-reload on"
        }
    }

    static func resolve(
        interval: AutoRefreshInterval,
        isInFlight: Bool,
        pauseReasons: [AutoReloadPauseReason],
        now: Date,
        cycleStartedAt: Date? = nil
    ) -> Self {
        let intervalLabel = "Every \(interval.displayName)"
        if isInFlight {
            return Self(state: .reloading, intervalLabel: intervalLabel)
        }
        if let first = pauseReasons.first {
            return Self(state: .paused(reason: first.shortLabel), intervalLabel: intervalLabel)
        }
        let progress: Double
        if let cycleStartedAt {
            let elapsed = max(0, now.timeIntervalSince(cycleStartedAt))
            progress = min(1, elapsed / Double(interval.rawValue))
        } else {
            progress = 0
        }
        return Self(state: .scheduled(progress: progress), intervalLabel: intervalLabel)
    }
}

public extension FocusedValues {
    var explorerCommandActions: ExplorerCommandActions? {
        get { self[ExplorerCommandActionsKey.self] }
        set { self[ExplorerCommandActionsKey.self] = newValue }
    }
}

/// The navigation deliberately has only one expandable catalog at a time:
/// tables in the selected database. A connection can expose thousands of
/// databases, so presenting that catalog as a nested sidebar tree is both slow
/// to scan and mismatched to the usual "work in one tenant" workflow.
@MainActor
public struct NativeShellView: View {
    @State private var didLoadInitialState = false
    @StateObject private var viewModel: ExplorerViewModel
    @State private var isDatabaseChooserPresented = false
    @State private var selectedRowIndexes = IndexSet()
    /// Table-level, not page-local: it survives paging, refresh, and sorting,
    /// and clears only when the tab or the table changes.
    @State private var columnSelection = GridColumnSelection()
    @State private var browseContainerWidth: CGFloat = 0
    @State private var tableDetailMode: TableDetailMode = .browse
    /// Query editor draft, owned here because the Query destination is torn
    /// down whenever the mode changes: text kept inside it would be lost on
    /// every trip to Browse and back. Held via the unobserved holder, not as a
    /// `@StateObject`, so a keystroke does not re-run the shell body.
    @State private var queryEditorSessionHolder = QueryEditorSessionHolder()
    @State private var completeExportNotice: CompleteExportNotice?
    @State private var isLargeTableExportConfirmationPresented = false
    @State private var largeTableExportEstimate: UInt64 = 0
    @State private var createTableSQLNotice: CompleteExportNotice?
    @State private var cellEditNotice: CompleteExportNotice?
    /// Cell value inspectors retained per tab. Only the active tab's entry is
    /// presented, as an overlay inside that tab's detail container, so the tab
    /// strip stays interactive and switching tabs never closes a modal.
    @State private var cellInspectors: [UUID: CellInspectorPresentation] = [:]
    @State private var targetedContextID: UUID?
    /// SQL suggestion panel visibility, reported up from the query editor so
    /// the Escape router can rank it against layers the user cannot currently
    /// see. Browse state such as an open row panel survives a switch into
    /// Query mode, so without this Escape closed an invisible panel.
    @State private var isSQLCompletionPresented = false
    /// Bumped to dismiss the suggestion panel; the panel lives inside an
    /// `NSPanel` owned by the editor's coordinator, so the router signals it
    /// with a token rather than reaching across.
    @State private var sqlCompletionDismissRequest = 0
    /// The window's single Escape owner. Every press resolves through
    /// `EscapeRouter` here instead of through per-view monitors, so the
    /// dismissal order is decided by layer order and never by which
    /// `NSEvent` monitor happened to register last.
    @State private var escapeMonitor: Any?
    /// Owned here rather than inside the scratchpad so the Escape router can
    /// see that a confirmation dialog owns the key.
    @State private var isScratchpadClearAllConfirmationPresented = false
    @FocusState private var focusedTableRegion: TableSidebarFocus?
    @State private var highlightedTableID: String?
    /// Floating in-page find (⌘F). Purely presentational: it filters the
    /// loaded page's visible rows and highlights matches without issuing a
    /// query or touching browse controls, selection identity, or the cache.
    @State private var gridFindVisible = false
    @State private var gridFindText = ""
    @State private var gridFindMatchOffset = 0
    @State private var gridFindScrollGeneration = 0
    /// Background find results. Computed off the main thread with a
    /// generation token (mirroring the snapshot-diff path); the body only
    /// reads them when `gridFindResultPageID` matches the current page.
    @State private var gridFindMatches: [GridFindMatch] = []
    @State private var gridFindSourceIndices: [Int] = []
    @State private var gridFindResultPageID: GridRenderedPageID?
    @State private var gridFindComputeGeneration = 0
    /// One bounded rendered-text matrix shared by cell display, width
    /// sampling, and the background find pass. Never written to SQLite.
    @State private var gridRenderedMemo = GridRenderedTextMemo()
    @FocusState private var gridFindFieldFocused: Bool
    @FocusState private var focusedConnectionRegion: ConnectionSidebarFocus?
    @State private var highlightedConnectionID: String?
    @Environment(\.openSettings) private var openSettings
    @Environment(\.openWindow) private var openWindow
    @ObservedObject private var diagnosticsStore: DiagnosticsStore

    public init(
        viewModel: @autoclosure @escaping () -> ExplorerViewModel,
        diagnosticsStore: DiagnosticsStore = .shared
    ) {
        _viewModel = StateObject(wrappedValue: viewModel())
        _diagnosticsStore = ObservedObject(wrappedValue: diagnosticsStore)
    }

    /// The active tab's inspector, if any. Background tabs keep their entries
    /// in `cellInspectors` but stay out of the view hierarchy while inactive,
    /// so their in-flight full-value reads suspend instead of resolving
    /// against the foreground tab's snapshot.
    private var activeCellInspector: CellInspectorPresentation? {
        cellInspectors[viewModel.activeContextID]
    }

    /// Recent rows are the canonical presentation for tables already visited
    /// in this database. Keeping those IDs out of the catalog section avoids
    /// duplicate selection tags, which would make SwiftUI paint two blue
    /// selections for one logical table.
    static func catalogRowsExcludingRecent(
        allTables: [ExplorerTable],
        recentTables: [ExplorerTable]
    ) -> [ExplorerTable] {
        let recentIDs = Set(recentTables.map(\.id))
        return allTables.filter { !recentIDs.contains($0.id) }
    }

    /// Decodes the first valid tab identifier supplied by SwiftUI's drop
    /// destination. Invalid payloads are rejected without changing context
    /// order; `moveContext` still owns the self-drop and identity checks.
    static func contextID(fromDropValues values: [String]) -> UUID? {
        values.lazy.compactMap(UUID.init(uuidString:)).first
    }

    public var body: some View {
        NavigationSplitView {
            sidebar
        } detail: {
            VStack(spacing: 0) {
                contextTabStrip
                Divider()
                detail
            }
            .overlay(alignment: .bottomTrailing) {
                if viewModel.isScratchpadPresented {
                    ScratchpadPanelView(
                        viewModel: viewModel,
                        isClearAllConfirmationPresented: $isScratchpadClearAllConfirmationPresented
                    )
                        .padding(16)
                        .transition(.move(edge: .trailing).combined(with: .opacity))
                }
            }
            .animation(Theme.Motion.standard, value: viewModel.isScratchpadPresented)
        }
        .ignoresSafeArea(.container, edges: .top)
        .navigationTitle(Text(""))
        .background(detailSurface)
        .background {
            // ⌘K opens the palette from anywhere in the window.
            Button("Open Command Palette") { viewModel.showCommandPalette() }
                .keyboardShortcut("k", modifiers: .command)
                .opacity(0)
                .accessibilityIdentifier("open-command-palette")
        }
        .overlay {
            if viewModel.isCommandPalettePresented {
                CommandPaletteView(viewModel: viewModel)
                    .transition(.opacity.combined(with: .scale(scale: 0.98)))
            }
        }
        .animation(Theme.Motion.quick, value: viewModel.isCommandPalettePresented)
        .onChange(of: viewModel.openSettingsRequest) { _, request in
            guard request > 0 else { return }
            openSettings()
        }
        .onChange(of: viewModel.exportRequestedFromPalette) { _, table in
            guard let table else { return }
            beginCompleteTableExport(table: table, format: .csv)
            viewModel.consumePaletteExportRequest()
        }
        .task {
            await loadInitialState()
        }
        .onAppear {
            installEscapeMonitor()
        }
        .onDisappear {
            removeEscapeMonitor()
        }
        .sheet(isPresented: $viewModel.isProfileEditorPresented) {
            ProfileEditorView(viewModel: viewModel)
        }
        .sheet(isPresented: $isDatabaseChooserPresented) {
            DatabaseChooserView(
                viewModel: viewModel,
                isPresented: $isDatabaseChooserPresented
            )
        }
        .alert(item: $completeExportNotice) { notice in
            Alert(
                title: Text(notice.title),
                message: Text(notice.message),
                dismissButton: .default(Text("OK"))
            )
        }
        .alert(item: $createTableSQLNotice) { notice in
            Alert(
                title: Text(notice.title),
                message: Text(notice.message),
                dismissButton: .default(Text("OK"))
            )
        }
        .alert(item: $cellEditNotice) { notice in
            Alert(
                title: Text(notice.title),
                message: Text(notice.message),
                dismissButton: .default(Text("OK"))
            )
        }
        .onChange(of: viewModel.activeContextID) { _, _ in
            // A chooser belongs to the context that presented it. Dismiss it
            // on tab switch so a delayed interaction cannot mutate a new tab.
            // Per-tab cell inspectors are deliberately retained: switching
            // tabs never closes another tab's modal. The auto-refresh editor
            // flag follows the newly active tab, so a background tab's modal
            // never suspends the foreground tab's refresh.
            isDatabaseChooserPresented = false
            selectedRowIndexes.removeAll()
            clearColumnSelection()
            viewModel.isCellEditorPresentedForAutoRefresh = cellInspectors[viewModel.activeContextID] != nil
        }
        .onChange(of: viewModel.selectedTable) { _, newTable in
            selectedRowIndexes.removeAll()
            clearColumnSelection()
            tableDetailMode = .browse
            // A table switch in the active tab discards that tab's inspector
            // as stale. Other tabs keep theirs. On a tab switch both the
            // context and the table change, but the destination tab's entry
            // still matches the new table, so it is retained.
            if activeCellInspector?.tableID != newTable?.id {
                cellInspectors.removeValue(forKey: viewModel.activeContextID)
                viewModel.isCellEditorPresentedForAutoRefresh = false
            }
        }
        .onChange(of: viewModel.rowDetailRowIndex) { _, rowIndex in
            // ↑↓ walking inside the panel keeps the grid's own selection in
            // lockstep so the highlight follows the inspected row.
            guard let rowIndex else { return }
            let target = IndexSet([rowIndex])
            if selectedRowIndexes != target { selectedRowIndexes = target }
        }
        .onChange(of: tableDetailMode) { _, mode in
            if mode == .overview { viewModel.loadTableOverview(force: false) }
        }
        .onChange(of: viewModel.completeTableExportState) { _, state in
            switch state {
            case let .succeeded(message):
                completeExportNotice = CompleteExportNotice(title: "Export complete", message: message)
            case let .failed(message):
                completeExportNotice = CompleteExportNotice(title: "Export failed", message: message)
            case .idle, .working:
                isLargeTableExportConfirmationPresented = false
            case let .needsConfirmation(estimatedRowCount):
                largeTableExportEstimate = estimatedRowCount
                isLargeTableExportConfirmationPresented = true
            }
        }
        .confirmationDialog(
            "Large Table Export",
            isPresented: $isLargeTableExportConfirmationPresented,
            titleVisibility: .visible,
            presenting: largeTableExportEstimate
        ) { estimate in
            Button("Export \(estimate.formatted()) Rows") {
                viewModel.confirmLargeTableExport()
            }
            Button("Cancel", role: .cancel) {
                viewModel.cancelLargeTableExport()
            }
        } message: { estimate in
            Text("This table has approximately \(estimate.formatted()) rows. Exporting may take a while.")
        }
        .onChange(of: viewModel.cellEditState) { _, state in
            if case let .failed(message) = state {
                cellEditNotice = CompleteExportNotice(title: "Cell edit failed", message: message)
            }
        }
        .modifier(WriteConfirmationModifier(viewModel: viewModel))
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            guard !viewModel.isWindowVisible else { return }
            viewModel.isWindowVisible = true
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didResignActiveNotification)) { _ in
            guard viewModel.isWindowVisible else { return }
            viewModel.isWindowVisible = false
        }
        .focusedSceneValue(\.explorerCommandActions, ExplorerCommandActions(
            canCreateTab: viewModel.canAddContext,
            canDuplicateTab: viewModel.canDuplicateContext,
            createTab: { viewModel.addContext() },
            duplicateTab: { viewModel.duplicateActiveContext() },
            closeTab: { viewModel.closeActiveTab() },
            canCycleTabs: viewModel.canCycleContexts,
            // The grid selection is cleared before the context swap so the
            // new tab's grid never paints one frame with the previous tab's
            // selection. The onChange backstops below stay as safety nets.
            nextTab: { clearGridSelection(); viewModel.activateNextContext() },
            previousTab: { clearGridSelection(); viewModel.activatePreviousContext() },
            selectTab: { index in clearGridSelection(); viewModel.activateContext(at: index) },
            tabCount: viewModel.contexts.count,
            canRefreshTable: viewModel.selectedTable != nil,
            refreshTable: { viewModel.refreshTable() },
            canGoToPreviousTable: viewModel.canGoToPreviousTable,
            goToPreviousTable: { viewModel.goToPreviousTable() },
            canGoToNextTable: viewModel.canGoToNextTable,
            goToNextTable: { viewModel.goToNextTable() },
            toggleScratchpad: { viewModel.toggleScratchpad() },
            canFindInGrid: viewModel.selectedTable != nil,
            findInGrid: { viewModel.requestGridFind() }
        ))
    }

    // MARK: - Escape routing

    /// Everything that can answer an Escape press, captured as one value. The
    /// router and the row panel's arrow monitor both read this, so "what is on
    /// top" can never be answered two different ways.
    private var escapeLayerState: EscapeLayerState {
        EscapeLayerState(
            alertPresented: isSystemDialogPresented,
            writeConfirmationPresented: viewModel.pendingWriteConfirmation != nil,
            profileEditorPresented: viewModel.isProfileEditorPresented,
            databaseChooserPresented: isDatabaseChooserPresented,
            commandPalettePresented: viewModel.isCommandPalettePresented,
            cellInspectorPresented: activeCellInspector != nil,
            sqlCompletionPresented: isSQLCompletionPresented,
            gridFindPresented: gridFindVisible,
            scratchpadPresented: viewModel.isScratchpadPresented,
            rowDetailPresented: viewModel.rowDetailRowIndex != nil,
            rowDetailColumnFilter: viewModel.rowDetailColumnFilter,
            tableSearchText: viewModel.tableSearchText,
            tableSearchFocused: focusedTableRegion != nil
        )
    }

    /// An AppKit alert or confirmation dialog runs its own modal loop and owns
    /// Escape for its Cancel/OK buttons. The router stands down entirely while
    /// one is up, otherwise it would close a layer *behind* the dialog.
    private var isSystemDialogPresented: Bool {
        completeExportNotice != nil
            || createTableSQLNotice != nil
            || cellEditNotice != nil
            || isLargeTableExportConfirmationPresented
            || isScratchpadClearAllConfirmationPresented
    }

    /// The one Escape consumer in the app. Installed for the window's lifetime
    /// rather than per layer so a press can never be handled twice, missed
    /// entirely, or forwarded down a chain that ends at AppKit's default
    /// "exit full screen".
    private func installEscapeMonitor() {
        if let escapeMonitor { NSEvent.removeMonitor(escapeMonitor) }
        escapeMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            // Modified presses are commands, not dismissals.
            guard event.keyCode == WindowKeyCode.escape,
                  !event.modifierFlags.contains(.command),
                  !event.modifierFlags.contains(.option) else { return event }
            let action = EscapeRouter.resolve(escapeLayerState)
            guard action.isHandled else { return event }
            perform(action)
            // Always consume a handled press: a consumed key cannot reach
            // AppKit, which is what kept Escape from exiting full screen.
            return nil
        }
    }

    private func removeEscapeMonitor() {
        if let escapeMonitor { NSEvent.removeMonitor(escapeMonitor) }
        escapeMonitor = nil
    }

    private func perform(_ action: EscapeAction) {
        switch action {
        case .none:
            break
        case .cancelWrite:
            viewModel.cancelPendingWrite()
        case .dismissProfileEditor:
            viewModel.isProfileEditorPresented = false
        case .dismissDatabaseChooser:
            isDatabaseChooserPresented = false
        case .dismissCommandPalette:
            viewModel.dismissCommandPalette()
        case .dismissCellInspector:
            // Matches the overlay's own cancel path, including the
            // auto-refresh suspension the inspector raises.
            cellInspectors.removeValue(forKey: viewModel.activeContextID)
            viewModel.isCellEditorPresentedForAutoRefresh = false
        case .dismissSQLCompletion:
            sqlCompletionDismissRequest += 1
            isSQLCompletionPresented = false
        case .closeGridFind:
            closeGridFind()
        case .hideScratchpad:
            viewModel.isScratchpadPresented = false
        case .clearRowDetailColumnFilter:
            viewModel.rowDetailColumnFilter = ""
        case .closeRowDetail:
            viewModel.closeRowDetail()
        case .clearTableSearch:
            viewModel.tableSearchText = ""
            highlightedTableID = nil
            focusedTableRegion = .search
        case .clearTableHighlight:
            highlightedTableID = nil
            focusedTableRegion = nil
        }
    }

    private func loadInitialState() async {
        guard !didLoadInitialState else { return }
        if viewModel.profilesState == .idle {
            await viewModel.loadProfiles()
        }
        guard !Task.isCancelled else { return }
        if case .failed = viewModel.profilesState { return }

        async let recentTables = viewModel.loadRecentTables()
        async let quickConnects = viewModel.loadQuickConnects()
        async let visitedTables = viewModel.loadRecentVisitedTables()
        async let timestampMode = viewModel.loadDefaultTimestampModePreference()
        await viewModel.restoreLastSessionIfEnabled()
        await recentTables
        await quickConnects
        await visitedTables
        await timestampMode
        guard !Task.isCancelled else { return }
        didLoadInitialState = true
    }

    /// The tab strip and the diagnostics pill share one row of layout, so the
    /// pill reserves its own trailing space instead of floating over the tabs.
    /// A floating overlay would slide the last tab and the New Tab button
    /// underneath the capsule on narrow windows.
    private var contextTabStrip: some View {
        HStack(spacing: 0) {
            ScrollView(.horizontal) {
                HStack(spacing: 4) {
                    ForEach(viewModel.contexts) { context in
                        ContextTabItem(
                            label: .resolve(fullTitle: context.title(profiles: viewModel.profiles)),
                            isActive: context.id == viewModel.activeContextID,
                            isDropTarget: targetedContextID == context.id,
                            onSelect: {
                                isDatabaseChooserPresented = false
                                clearGridSelection()
                                viewModel.activateContext(context.id)
                            },
                            onClose: {
                                isDatabaseChooserPresented = false
                                viewModel.closeContext(context.id)
                            }
                        )
                        .accessibilityIdentifier("context-tab-\(context.id.uuidString)")
                        .draggable(context.id.uuidString)
                        .dropDestination(for: String.self) { values, _ in
                            guard
                                let sourceID = Self.contextID(fromDropValues: values),
                                viewModel.moveContext(sourceID: sourceID, relativeTo: context.id)
                            else { return false }
                            targetedContextID = nil
                            return true
                        } isTargeted: { isTargeted in
                            if isTargeted {
                                targetedContextID = context.id
                            } else if targetedContextID == context.id {
                                targetedContextID = nil
                            }
                        }
                    }

                    Button {
                        isDatabaseChooserPresented = false
                        viewModel.addContext()
                    } label: {
                        Label("New Tab", systemImage: "plus")
                    }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.plain)
                    .foregroundStyle(.secondary)
                    .disabled(!viewModel.canAddContext)
                    .help(viewModel.canAddContext ? "New context tab (⌘T)" : "Maximum 8 tabs")
                    .padding(6)
                    .hoverHighlight(cornerRadius: Theme.Radius.control)
                    .accessibilityIdentifier("add-context-tab")
                }
                .padding(.horizontal, 10)
            }
            .scrollIndicators(.hidden)

            DiagnosticsCaptureIndicator(state: diagnosticsStore.captureState) {
                openWindow(id: "diagnostics")
            }
            .padding(.trailing, 10)
            .padding(.leading, 4)
        }
        .frame(height: 36)
        .background(.bar)
        .accessibilityIdentifier("context-tab-strip")
    }

    private var sidebar: some View {
        Group {
            if viewModel.selectedDatabase == nil {
                connectionSelectionSidebar
            } else {
                VStack(alignment: .leading, spacing: 0) {
                    compactContext
                        .padding(.horizontal, 12)
                        .padding(.top, 32)
                        .padding(.bottom, 12)
                    Divider()
                    tablesSection
                    if let profile = selectedProfile {
                        Divider()
                        HStack(spacing: Theme.Space.s) {
                            Label(profile.name, systemImage: "externaldrive.connected.to.line.below")
                                .lineLimit(1)
                                .font(Theme.Typography.caption)
                                .foregroundStyle(.secondary)
                            Spacer()
                            AccessModeBadge(accessMode: profile.accessMode)
                            ConnectionStatusBadge(status: viewModel.connectionStatus)
                        }
                        .padding(Theme.Space.m)
                    }
                }
            }
        }
        // Keep navigation contextual rather than card-like: the sidebar is a
        // single app-level surface, with a deliberate straight boundary to
        // the active tab's detail area.
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(sidebarSurface)
        .overlay(alignment: .trailing) {
            Rectangle()
                .fill(sidebarDivider)
                .frame(width: 1)
                .allowsHitTesting(false)
        }
        .navigationSplitViewColumnWidth(min: 260, ideal: 320, max: 480)
        .accessibilityIdentifier("app-sidebar")
    }

    // Keep the detail column opaque even when the app is launched from an
    // older bundle or the window compositor is showing a translucent frame.
    private var sidebarSurface: Color { Theme.sidebarBackground }
    private var sidebarDivider: Color { Theme.divider }
    private var detailSurface: Color { Theme.contentBackground }

    private var connectionSelectionSidebar: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Connections")
                        .font(.headline)
                    Text("Choose a connection, then a database.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button {
                    chooseSequelAceExport()
                } label: {
                    Label("Import Sequel Ace Favorites", systemImage: "arrow.down.doc")
                }
                .labelStyle(.iconOnly)
                .help("Import Sequel Ace favorites")
                Button { viewModel.startNewProfile() } label: {
                    Label("Add Connection", systemImage: "plus")
                }
                .labelStyle(.iconOnly)
            }
            .padding(.horizontal, 12)
            .padding(.top, 32)
            .padding(.bottom, 12)

            Divider()

            connectionList

            if let profile = selectedProfile {
                Divider()
                HStack(spacing: Theme.Space.s) {
                    Label(profile.name, systemImage: "externaldrive.connected.to.line.below")
                        .lineLimit(1)
                    Spacer()
                    AccessModeBadge(accessMode: profile.accessMode)
                    ConnectionStatusBadge(status: viewModel.connectionStatus)
                }
                .padding(Theme.Space.m)
            }
        }
        .accessibilityIdentifier("connection-selection-sidebar")
    }

    @ViewBuilder
    private var connectionList: some View {
        switch viewModel.profilesState {
        case .idle, .loading:
            Spacer()
            ProgressView("Loading connections…")
            Spacer()
        case let .failed(message):
            Spacer()
            RetryRow(message: message) { Task { await viewModel.loadProfiles() } }
                .padding(12)
            Spacer()
        case .empty:
            Spacer()
            ContentUnavailableView {
                Label("No connections", systemImage: "externaldrive.connected.to.line.below")
            } description: {
                Text("Add a connection to begin.")
            } actions: {
                Button("Add Connection") { viewModel.startNewProfile() }
                Button("Import Sequel Ace Favorites") { chooseSequelAceExport() }
            }
            Spacer()
        case .loaded:
            List(selection: connectionHighlightBinding) {
                ForEach(connectionGroups) { group in
                    Section(group.name) {
                        ForEach(group.profiles) { profile in
                            connectionRow(profile)
                        }
                    }
                }
            }
            .listStyle(.plain)
            .scrollContentBackground(.hidden)
            .background(.clear)
            .focusable()
            .focused($focusedConnectionRegion, equals: .list)
            .onKeyPress(.return) {
                guard focusedConnectionRegion == .list else { return .ignored }
                commitHighlightedConnection()
                return .handled
            }
            .onAppear {
                highlightedConnectionID = viewModel.selectedProfileID
            }
            .onChange(of: connectionProfileIDs) { _, ids in
                if let highlightedConnectionID, !ids.contains(highlightedConnectionID) {
                    self.highlightedConnectionID = nil
                }
            }
            .onChange(of: viewModel.selectedProfileID) { _, _ in
                highlightedConnectionID = nil
            }
            .onMoveCommand { direction in
                guard let direction = ConnectionSidebarMoveDirection(direction) else { return }
                moveConnectionHighlight(direction)
            }
            .accessibilityIdentifier("connection-list")
        }
    }

    private func connectionRow(_ profile: ExplorerProfile) -> some View {
        HStack(spacing: Theme.Space.s) {
            Label(profile.name, systemImage: "externaldrive.connected.to.line.below")
                .lineLimit(1)
            Spacer()
            if profile.id == viewModel.selectedProfileID {
                ConnectionStatusBadge(status: viewModel.connectionStatus)
            }
        }
        .contentShape(Rectangle())
        .tag(profile.id)
        .onTapGesture {
            highlightedConnectionID = profile.id
            commit(profile)
        }
        .hoverHighlight(cornerRadius: 6)
        .contextMenu {
            Button("Edit Connection") { viewModel.edit(profile: profile) }
            Button("Delete Connection", role: .destructive) {
                Task { await viewModel.delete(profile: profile) }
            }
        }
        .accessibilityIdentifier("connection-\(profile.id)")
    }

    private var connectionHighlightBinding: Binding<String?> {
        Binding(
            get: { highlightedConnectionID ?? viewModel.selectedProfileID },
            set: { highlightedConnectionID = $0 }
        )
    }

    private var connectionProfileIDs: [String] {
        ConnectionSidebarKeyboardNavigation.orderedProfiles(viewModel.profiles).map(\.id)
    }

    private func moveConnectionHighlight(_ direction: ConnectionSidebarMoveDirection) {
        guard let nextID = ConnectionSidebarKeyboardNavigation.movedSelection(
            currentID: highlightedConnectionID,
            in: ConnectionSidebarKeyboardNavigation.orderedProfiles(viewModel.profiles),
            direction: direction
        ) else { return }
        highlightedConnectionID = nextID
        focusedConnectionRegion = .list
    }

    private func commitHighlightedConnection() {
        guard let profile = ConnectionSidebarKeyboardNavigation.profile(
            withID: highlightedConnectionID,
            in: ConnectionSidebarKeyboardNavigation.orderedProfiles(viewModel.profiles)
        ) else { return }
        commit(profile)
    }

    private func commit(_ profile: ExplorerProfile) {
        viewModel.select(profile: profile)
        presentDatabaseChooser()
        highlightedConnectionID = nil
    }

    private var compactContext: some View {
        VStack(alignment: .leading, spacing: Theme.Space.s) {
            HStack(spacing: Theme.Space.xs + 2) {
                if let profile = selectedProfile {
                    Label(profile.name, systemImage: "externaldrive.connected.to.line.below")
                        .lineLimit(1)
                }
                Spacer()
                Menu {
                    Button("Change Connection…") {
                        resetToConnectionChoice()
                    }
                    Button("Change Database…") { presentDatabaseChooser() }
                    if let database = viewModel.selectedDatabase {
                        Button("Reload Tables") {
                            viewModel.loadTables(in: database, refresh: true)
                        }
                        .help("Reload the table list for this database")
                    }
                    if let profile = selectedProfile {
                        Divider()
                        Button("Edit Connection") { viewModel.edit(profile: profile) }
                        Button("Delete Connection", role: .destructive) {
                            Task { await viewModel.delete(profile: profile) }
                        }
                    }
                } label: {
                    Image(systemName: "ellipsis.circle")
                }
                .menuStyle(.borderlessButton)
            }
        }
    }

    private func chooseSequelAceExport() {
        let panel = NSOpenPanel()
        panel.title = "Import Sequel Ace Favorites"
        panel.message = "Choose a SequelAceFavorites.plist export."
        panel.allowedContentTypes = [.propertyList]
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        Task { await viewModel.importSequelAce(from: url) }
    }

    private var connectionGroups: [ConnectionGroup] {
        let grouped = Dictionary(grouping: viewModel.profiles) { profile in
            let folder = profile.folder?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return folder.isEmpty ? "Connections" : folder
        }
        return grouped.keys.sorted { lhs, rhs in
            if lhs == "Connections" { return true }
            if rhs == "Connections" { return false }
            return lhs.localizedStandardCompare(rhs) == .orderedAscending
        }.compactMap { key in
            guard let profiles = grouped[key] else { return nil }
            return ConnectionGroup(
                name: key,
                profiles: profiles.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
            )
        }
    }

    private func presentDatabaseChooser() {
        guard viewModel.selectedProfileID != nil else { return }
        if viewModel.databasesState == .idle {
            viewModel.startDatabaseSearch(refresh: false)
        }
        isDatabaseChooserPresented = true
    }

    private func resetToConnectionChoice() {
        viewModel.clearActiveContextSelection()
    }

    @ViewBuilder
    private var connectionContext: some View {
        if case let .failed(message) = viewModel.profilesState {
            RetryRow(message: message) {
                Task { await viewModel.loadProfiles() }
            }
        } else if viewModel.profiles.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                Label("No connections", systemImage: "externaldrive.connected.to.line.below")
                    .font(.headline)
                Text("Add a connection to start browsing databases.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Button("Add Connection") { viewModel.startNewProfile() }
            }
        } else {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                VStack(alignment: .leading, spacing: 4) {
                    Text("Connection")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    connectionPicker
                }
                Spacer(minLength: 0)
                if let profile = selectedProfile {
                    Menu {
                        Button("Edit Connection") { viewModel.edit(profile: profile) }
                        Divider()
                        Button("Delete Connection", role: .destructive) {
                            Task { await viewModel.delete(profile: profile) }
                        }
                    } label: {
                        Image(systemName: "ellipsis.circle")
                    }
                    .menuStyle(.borderlessButton)
                    .accessibilityLabel("Connection actions")
                }
            }
        }
    }

    @ViewBuilder
    private var connectionPicker: some View {
        if let selectedProfileID = viewModel.selectedProfileID {
            Picker("Connection", selection: Binding(
                get: { selectedProfileID },
                set: { id in
                    if let profile = viewModel.profiles.first(where: { $0.id == id }) {
                        viewModel.select(profile: profile)
                    }
                }
            )) {
                ForEach(viewModel.profiles) { profile in
                    Text(profile.name).tag(profile.id)
                }
            }
            .labelsHidden()
            .accessibilityIdentifier("connection-picker")
        } else {
            Menu("Choose connection") {
                ForEach(viewModel.profiles) { profile in
                    Button(profile.name) { viewModel.select(profile: profile) }
                }
            }
            .menuStyle(.borderedButton)
            .accessibilityIdentifier("connection-picker")
        }
    }

    private var activeDatabaseContext: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("Database")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button(viewModel.selectedDatabase == nil ? "Choose…" : "Change…") {
                    isDatabaseChooserPresented = true
                    if viewModel.databasesState == .idle {
                        viewModel.startDatabaseSearch(refresh: false)
                    }
                }
                .disabled(viewModel.selectedProfileID == nil)
                .keyboardShortcut("d", modifiers: [.command, .shift])
            }

            if let database = viewModel.selectedDatabase {
                Label(database.name, systemImage: "cylinder")
                    .font(.headline)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .help(database.name)
                    .accessibilityIdentifier("active-database")
            } else if viewModel.selectedProfileID != nil {
                Text("Choose a database to see its tables.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                Text("Choose a connection first.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private var tablesSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: Theme.Space.s) {
                Text("Tables")
                    .font(Theme.Typography.title)
                Spacer()
                if case let .loaded(tables) = viewModel.tablesState {
                    Text("\(viewModel.filteredTables.count) of \(tables.count)")
                        .font(Theme.Typography.caption)
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, Theme.Space.xs + 2)
                        .padding(.vertical, 1)
                        .background(Theme.neutralWash, in: Capsule())
                        .monospacedDigit()
                }
            }
            .padding(.horizontal, Theme.Space.m)
            .padding(.top, Theme.Space.m)

            if viewModel.selectedDatabase != nil {
                SearchFieldChrome(
                    isFocused: focusedTableRegion == .search,
                    onClear: viewModel.tableSearchText.isEmpty ? nil : {
                        viewModel.tableSearchText = ""
                        highlightedTableID = nil
                        focusedTableRegion = .search
                    }
                ) {
                    TextField("Filter tables", text: $viewModel.tableSearchText)
                }
                    .focused($focusedTableRegion, equals: .search)
                    // TextField normally reserves the arrows for caret
                    // movement. Focus never leaves this field, so it handles
                    // every arrow press; a focused List would consume later
                    // arrows itself and strand the highlight.
                    .onKeyPress(.upArrow) {
                        moveTableHighlight(.up)
                        return .handled
                    }
                    .onKeyPress(.downArrow) {
                        moveTableHighlight(.down)
                        return .handled
                    }
                    .padding(.horizontal, 12)
                    .accessibilityIdentifier("table-search")
            }

            tableList
        }
        .onMoveCommand { direction in
            guard let direction = TableSidebarMoveDirection(direction) else { return }
            moveTableHighlight(direction)
        }
        .onSubmit {
            commitHighlightedTable()
        }
        .onChange(of: viewModel.tableSearchText) { _, _ in
            // A search edit invalidates the old row identity. The next arrow
            // intentionally enters at the relevant edge of the new results.
            highlightedTableID = nil
        }
        .onChange(of: keyboardTableIDs) { _, ids in
            if let highlightedTableID, !ids.contains(highlightedTableID) {
                self.highlightedTableID = nil
            }
        }
        .onChange(of: viewModel.selectedTable?.id) { _, _ in
            // A click or Return commits the row; the pending keyboard preview
            // should not remain as a second visual selection.
            highlightedTableID = nil
        }
    }

    @ViewBuilder
    private var tableList: some View {
        switch viewModel.tablesState {
        case .idle:
            Spacer()
            ContentUnavailableView(
                "No database selected",
                systemImage: "tablecells",
                description: Text("Tables appear here for the active database.")
            )
            Spacer()
        case .loading:
            Spacer()
            ProgressView("Loading tables…")
            Spacer()
        case .empty:
            Spacer()
            ContentUnavailableView("No tables found", systemImage: "tablecells")
            Spacer()
        case let .failed(message):
            Spacer()
            RetryRow(message: message) {
                viewModel.retryCurrentLoad()
            }
            .padding(.horizontal, 12)
            Spacer()
        case .loaded:
            if viewModel.filteredTables.isEmpty, viewModel.recentTables.isEmpty {
                Spacer()
                ContentUnavailableView(
                    "No matching tables",
                    systemImage: "magnifyingglass",
                    description: Text("Try a different table name.")
                )
                Spacer()
            } else {
                VStack(spacing: 0) {
                    if viewModel.tableCatalogHasMore {
                        Label("Showing the first 5,000 tables. Reload tables to check for catalog changes.", systemImage: "magnifyingglass")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 8)
                    }
                    // Row buttons own mouse activation. Keeping List selection
                    // here makes the first click a selection gesture on some
                    // AppKit paths instead of opening the table.
                    // The list reconciles thousands of rows, so it lives in
                    // an equatable child: unrelated shell publishes (filter
                    // keystrokes, row counts) skip it entirely instead of
                    // re-reconciling every row per character.
                    ScrollViewReader { proxy in
                        TableSidebarListView(
                            inputs: TableSidebarListInputs(
                                filteredTables: viewModel.filteredTables,
                                recentTables: viewModel.recentTables,
                                selectedTableID: viewModel.selectedTable?.id,
                                highlightedTableID: highlightedTableID,
                                isListFocused: focusedTableRegion == .list
                            ),
                            onSelect: { table in
                                if NSEvent.modifierFlags.contains(.command) {
                                    viewModel.openTable(inNewTab: table)
                                } else {
                                    clearGridSelection()
                                    viewModel.select(table: table)
                                }
                            },
                            onCopyTableName: { copyTableName($0) },
                            onCopyCreateTableSQL: { copyCreateTableSQL(table: $0) },
                            onBeginCompleteExport: { beginCompleteTableExport(table: $0, format: $1) },
                            onOpenWithoutSavedFilters: { viewModel.openTableWithoutSavedFilters($0) },
                            onForgetSavedFilters: { viewModel.forgetSavedFilters($0) }
                        )
                        .equatable()
                        .onChange(of: viewModel.tableSearchText) { _, _ in
                            // Filtering shrinks the list under the current
                            // scroll offset, which strands the viewport in
                            // empty space. Re-anchor to the top on every edit.
                            if let topID = keyboardTables.first?.id {
                                proxy.scrollTo(topID, anchor: .top)
                            }
                        }
                        .onChange(of: highlightedTableID) { _, newID in
                            // The list never holds focus, so nothing else scrolls
                            // the keyboard preview into view.
                            guard let newID else { return }
                            proxy.scrollTo(newID, anchor: .center)
                        }
                    }
                }
            }
        }
    }

    /// Clears the grid selection before a context/table swap lands, so the
    /// incoming page never paints one frame with the outgoing selection.
    /// Skipped when already empty so the swap costs no extra body evaluation.
    private func clearGridSelection() {
        if !selectedRowIndexes.isEmpty { selectedRowIndexes.removeAll() }
        clearColumnSelection()
    }

    /// Skipped when already empty for the same reason as `clearGridSelection`.
    private func clearColumnSelection() {
        if !columnSelection.isEmpty { columnSelection = GridColumnSelection() }
    }

    private var keyboardTables: [ExplorerTable] {
        TableSidebarKeyboardNavigation.visibleTables(
            filteredTables: viewModel.filteredTables,
            recentTables: viewModel.recentTables
        )
    }

    private var keyboardTableIDs: [String] { keyboardTables.map(\.id) }

    private func moveTableHighlight(_ direction: TableSidebarMoveDirection) {
        guard let nextID = TableSidebarKeyboardNavigation.movedSelection(
            currentID: highlightedTableID,
            in: keyboardTables,
            direction: direction
        ) else { return }
        highlightedTableID = nextID
    }

    private func commitHighlightedTable() {
        guard let table = TableSidebarKeyboardNavigation.table(
            withID: highlightedTableID,
            in: keyboardTables
        ) else { return }
        if NSEvent.modifierFlags.contains(.command) {
            viewModel.openTable(inNewTab: table)
        } else {
            clearGridSelection()
            viewModel.select(table: table)
        }
        highlightedTableID = nil
    }

    /// Steps the find lens to the next/previous match with wraparound. The
    /// match's row becomes the grid selection (without opening the row
    /// detail panel) and is scrolled into view.
    private func moveGridFind(by delta: Int, matches: [GridFindMatch]) {
        guard !matches.isEmpty else { return }
        gridFindMatchOffset = delta > 0
            ? GridFind.nextIndex(after: gridFindMatchOffset, count: matches.count)
            : GridFind.previousIndex(before: gridFindMatchOffset, count: matches.count)
        let match = matches[min(gridFindMatchOffset, matches.count - 1)]
        selectedRowIndexes = IndexSet(integer: match.row)
        gridFindScrollGeneration &+= 1
    }

    private func closeGridFind() {
        gridFindVisible = false
        gridFindText = ""
        gridFindMatchOffset = 0
        gridFindFieldFocused = false
    }

    /// Cancels any in-flight background find by orphaning its generation.
    private func cancelGridFindCompute() {
        gridFindComputeGeneration &+= 1
        gridFindMatches = []
        gridFindSourceIndices = []
        gridFindResultPageID = nil
    }

    /// Resolves the in-page find lens off the main thread. The rendered-text
    /// matrix (timestamp plans included, so filtering and the cell wash
    /// always agree) is built in a detached task and shared into the grid
    /// memo; only the guarded MainActor apply touches view state. Blank
    /// queries skip the work entirely and clear stale results.
    private func launchGridFindCompute() {
        guard case let .loaded(snapshot) = viewModel.tableState, !snapshot.columns.isEmpty else {
            cancelGridFindCompute()
            return
        }
        let query = gridFindText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard gridFindVisible, !query.isEmpty else {
            cancelGridFindCompute()
            return
        }
        let plans = TimestampDisplayPlan.prepared(for: snapshot, viewModel: viewModel)
        let plansSignature = TimestampDisplayPlan.signature(of: plans)
        let pageID = GridRenderedPageID(snapshot: TableGridSnapshot(snapshot: snapshot))
        let generation = viewModel.timestampDisplayGeneration
        let cells = snapshot.cells
        let table = snapshot.table
        let loadedAt = snapshot.loadedAt
        gridFindComputeGeneration &+= 1
        let token = gridFindComputeGeneration
        Task { @MainActor in
            let computed = await Task.detached {
                let matrix: [[String]] = cells.map { row in
                    row.enumerated().map { column, cell in
                        (plans[safe: column] ?? nil)?.render(cell) ?? cell.displayText
                    }
                }
                let matches = GridFind.matches(displayTexts: matrix, query: query)
                return (matrix, matches, GridFind.visibleSourceIndices(matches: matches))
            }.value
            guard token == gridFindComputeGeneration,
                  case let .loaded(current) = viewModel.tableState,
                  current.table == table,
                  current.loadedAt == loadedAt
            else { return }
            // Stored on the main thread under the generation guard so a
            // superseded page can never repopulate the one-page memo.
            gridRenderedMemo.store(
                computed.0,
                pageID: pageID,
                generation: generation,
                plansSignature: plansSignature
            )
            gridFindMatches = computed.1
            gridFindSourceIndices = computed.2
            gridFindResultPageID = pageID
            gridFindMatchOffset = min(gridFindMatchOffset, max(computed.1.count - 1, 0))
        }
    }

    @ViewBuilder
    private var detail: some View {
        VStack(spacing: 0) {
            detailContextBar
            Divider()
            tableDetail
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background(detailSurface)
        .overlay {
            // Scoped to the active tab's detail container, below the tab
            // strip: the modal dims only this tab's content, so the strip
            // stays interactive and switching tabs never closes the modal.
            if let editor = activeCellInspector {
                cellInspectorOverlay(editor: editor)
            }
        }
    }

    /// Modal value inspector for the active tab. It is an in-layout overlay,
    /// not a window sheet, so it cannot cover the tab strip and a tab switch
    /// only hides it instead of dismissing it. In-progress edits survive the
    /// round trip because the entry stays keyed by tab while backgrounded.
    private func cellInspectorOverlay(editor: CellInspectorPresentation) -> some View {
        ZStack {
            Color.black.opacity(0.25)
            CellValueEditorSheet(
                columnName: editor.columnName,
                value: editor.value,
                readOnly: editor.readOnly,
                readOnlyMessage: editor.readOnlyMessage,
                loadFullValue: editor.loadFullValue,
                timestampPreview: editor.timestampPreview,
                onSave: { value, _ in
                    // Close the modal immediately. The database write is
                    // intentionally independent of the inspector lifetime, and
                    // the view model guards the completion against a tab
                    // switch that lands mid-flight.
                    cellInspectors.removeValue(forKey: editor.contextID)
                    viewModel.isCellEditorPresentedForAutoRefresh = false
                    Task { @MainActor in
                        await viewModel.requestCellUpdateConfirmation(row: editor.row, column: editor.column, newValue: value)
                    }
                },
                onCancel: {
                    cellInspectors.removeValue(forKey: editor.contextID)
                    viewModel.isCellEditorPresentedForAutoRefresh = false
                }
            )
            .id(editor.id)
            .frame(minWidth: 560, idealWidth: 700, maxWidth: 760, minHeight: 420, idealHeight: 500, maxHeight: 600)
            .background(Theme.raisedBackground, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .overlay {
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .stroke(Theme.cardStroke, lineWidth: 1)
            }
            .shadow(color: .black.opacity(0.25), radius: 24, x: 0, y: 8)
            .padding(32)
        }
        .onAppear { installEscapeMonitor() }
        .onDisappear { installEscapeMonitor() }
        .accessibilityIdentifier("cell-inspector-overlay")
    }

    private var detailContextBar: some View {
        HStack(spacing: 8) {
            Image(systemName: "externaldrive.connected.to.line.below")
                .foregroundStyle(.secondary)
            if let profile = selectedProfile {
                Text(profile.name)
                    .lineLimit(1)
                    .truncationMode(.middle)
            } else {
                Text("No connection")
                    .foregroundStyle(.secondary)
            }
            if let database = viewModel.selectedDatabase {
                Image(systemName: "chevron.right")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
                Button {
                    isDatabaseChooserPresented = true
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: "cylinder")
                        Text(database.name)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Image(systemName: "chevron.down")
                            .font(.caption.weight(.semibold))
                    }
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .help("Change database")
                .accessibilityIdentifier("active-database")
            }
            if let table = viewModel.selectedTable {
                Image(systemName: "chevron.right")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
                Label(table.name, systemImage: "tablecells")
                    .font(.headline)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .help(table.name)
                    .accessibilityIdentifier("active-table")
                    .contextMenu {
                        Button("Copy Table Name") {
                            copyTableName(table)
                        }
                        .accessibilityIdentifier("copy-active-table-name")
                    }
                    .onTapGesture(count: 2) {
                        copyTableName(table)
                    }
            } else {
                Text("No table selected")
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("active-table")
            }
            Spacer()
            Picker(selection: $tableDetailMode) {
                ForEach(TableDetailMode.allCases) { mode in
                    Label(mode.title, systemImage: mode.systemImage).tag(mode)
                }
            } label: {
                EmptyView()
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .frame(width: 240)
            .disabled(viewModel.selectedTable == nil)
            .accessibilityIdentifier("table-detail-mode")
        }
        .font(.subheadline)
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        .accessibilityIdentifier("active-context")
    }

    @ViewBuilder
    private var tableDetail: some View {
        if tableDetailMode == .query {
            QueryDetailView(
                viewModel: viewModel,
                session: queryEditorSessionHolder.session,
                onCompletionVisibilityChange: { isSQLCompletionPresented = $0 },
                completionDismissRequest: sqlCompletionDismissRequest
            )
        } else {
            tableBrowseOrOverviewDetail
        }
    }

    @ViewBuilder
    private var tableBrowseOrOverviewDetail: some View {
        switch viewModel.tableState {
        case let .loaded(snapshot):
            if snapshot.columns.isEmpty {
                // Some servers can report a table name but no visible columns
                // after a schema change or when metadata privileges differ
                // from row privileges. Do not construct TableGridSnapshot:
                // it deliberately rejects an invalid zero-column grid.
                ContentUnavailableView {
                    Label("Table is unavailable", systemImage: "exclamationmark.triangle")
                } description: {
                    Text("This table may have been removed or you may not have permission to view its columns.")
                } actions: {
                    Button("Refresh") { viewModel.refreshTable() }
                }
                .accessibilityIdentifier("unavailable-table")
            } else if tableDetailMode == .overview {
                tableOverviewDetail(snapshot: snapshot)
            } else {
                let timestampPlans = TimestampDisplayPlan.prepared(for: snapshot, viewModel: viewModel)
                let plansSignature = TimestampDisplayPlan.signature(of: timestampPlans)
                let pageID = GridRenderedPageID(snapshot: TableGridSnapshot(snapshot: snapshot))
                VStack(spacing: 0) {
                    // In-page find resolves against the same rendered text the
                    // grid shows (timestamp plans included) so row filtering
                    // and the cell wash always agree. Matches are computed on
                    // a background task and published with a generation token;
                    // the body itself never pays O(rows x cols) per
                    // evaluation. While a fresh computation is in flight the
                    // grid keeps showing the unfiltered page.
                    let findQuery = gridFindText.trimmingCharacters(in: .whitespacesAndNewlines)
                    let findMatches: [GridFindMatch] = gridFindResultPageID == pageID ? gridFindMatches : []
                    let findFiltering = gridFindVisible && !findQuery.isEmpty
                    let findSourceIndices = findFiltering
                        ? (gridFindResultPageID == pageID ? gridFindSourceIndices : Array(snapshot.cells.indices))
                        : Array(snapshot.cells.indices)
                    let gridSnapshot = findFiltering
                        ? TableGridSnapshot(
                            columns: snapshot.columns,
                            cells: findSourceIndices.map { snapshot.cells[$0] },
                            sourceTable: snapshot.table,
                            loadedAt: snapshot.loadedAt,
                            // Carried so two searches matching the same number of
                            // rows cannot share one rendered page — or one
                            // rendered-text memo entry.
                            sourceRowIndices: findSourceIndices
                        )
                        : TableGridSnapshot(snapshot: snapshot)
                    let findCurrentMatch = findMatches.isEmpty
                        ? nil
                        : findMatches[min(gridFindMatchOffset, findMatches.count - 1)]
                    let findScrollTarget = findCurrentMatch.flatMap { findSourceIndices.firstIndex(of: $0.row) }
                    tableToolbar(snapshot: snapshot, findMatches: findMatches)
                    if let retainedError = viewModel.retainedDataError {
                        retainedDataBanner(message: retainedError)
                    }
                    HStack(spacing: 0) {
                        ZStack(alignment: .top) {
                            TableGridView(
                            snapshot: gridSnapshot,
                            sortColumn: viewModel.sortColumn,
                            sortDirection: viewModel.sortDirection,
                            sortScope: viewModel.sortScope,
                            onHeaderMenu: { columnName in
                                makeHeaderMenu(snapshot: snapshot, columnName: columnName)
                            },
                            onSelectionChange: { visibleIndexes in
                                let sourceIndexes = findFiltering
                                    ? GridFind.sourceSelection(from: visibleIndexes, sourceIndices: findSourceIndices)
                                    : visibleIndexes
                                selectedRowIndexes = sourceIndexes
                                viewModel.updateRowDetail(for: sourceIndexes)
                            },
                            onContextMenu: { rows in
                                makeExportContextMenu(
                                    snapshot: snapshot,
                                    selectedRows: findFiltering
                                        ? GridFind.sourceSelection(from: rows, sourceIndices: findSourceIndices)
                                        : rows
                                )
                            },
                            selectedRows: findFiltering
                                ? GridFind.visibleSelection(from: selectedRowIndexes, sourceIndices: findSourceIndices)
                                : selectedRowIndexes,
                            onCellDoubleClick: { row, column in
                                let sourceRow = findFiltering && findSourceIndices.indices.contains(row)
                                    ? findSourceIndices[row]
                                    : row
                                let hasPrimaryKey = snapshot.columns.contains(where: \.isPrimaryKey)
                                let readOnly = !viewModel.isCellEditingAllowed || !hasPrimaryKey
                                presentCellInspector(
                                    snapshot: snapshot,
                                    row: sourceRow,
                                    column: column,
                                    readOnly: readOnly,
                                    readOnlyMessage: !viewModel.isCellEditingAllowed
                                        ? "Editing is disabled for this read-only connection."
                                        : (hasPrimaryKey ? nil : "This table has no primary key, so editing is disabled.")
                                )
                            },
                            onCellContextMenu: { row, column, visibleSelected in
                                let sourceRow = findFiltering && findSourceIndices.indices.contains(row)
                                    ? findSourceIndices[row]
                                    : row
                                return makeCellContextMenu(
                                    snapshot: snapshot,
                                    row: sourceRow,
                                    column: column,
                                    selectedRows: findFiltering
                                        ? GridFind.sourceSelection(from: visibleSelected, sourceIndices: findSourceIndices)
                                        : visibleSelected
                                )
                            },
                            diff: viewModel.snapshotDiff,
                            displayTextOverride: { column, cell in
                                (timestampPlans[safe: column] ?? nil)?.render(cell)
                            },
                            displayGeneration: viewModel.timestampDisplayGeneration,
                            findText: findFiltering ? findQuery : "",
                            scrollToRow: findScrollTarget,
                            scrollGeneration: gridFindScrollGeneration,
                            renderedTextMemo: gridRenderedMemo,
                            renderSignature: plansSignature,
                            selectedColumns: columnSelection,
                            onColumnSelectionChange: { columnSelection = $0 }
                        )
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .accessibilityIdentifier("live-table-grid")

                            if viewModel.isTableRefreshInFlight {
                                RefreshProgressStrip()
                                    .transition(.opacity)
                            }
                        }
                        .animation(Theme.Motion.quick, value: viewModel.isTableRefreshInFlight)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)

                        if viewModel.rowDetailRowIndex != nil {
                            RowDetailPanelDivider { delta in
                                viewModel.setRowDetailPanelWidth(
                                    viewModel.resolvedRowDetailPanelWidth(containerWidth: browseContainerWidth) + delta
                                )
                            }
                            RowDetailPanelView(
                                viewModel: viewModel,
                                snapshot: snapshot,
                                cellInspectorPresented: activeCellInspector != nil,
                                isDatabaseChooserPresented: isDatabaseChooserPresented,
                                isGridFindVisible: gridFindVisible,
                                shellAlertPresented: isSystemDialogPresented
                            )
                                .frame(width: viewModel.resolvedRowDetailPanelWidth(containerWidth: browseContainerWidth))
                                .transition(.move(edge: .trailing).combined(with: .opacity))
                                // Scoped to the panel: the grid snaps to its new
                                // width instantly instead of tweening an AppKit
                                // table frame, which janks every animation tick.
                                .animation(Theme.Motion.quick, value: viewModel.rowDetailRowIndex)
                        }
                    }
                    .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { browseContainerWidth = $0 }

                    Divider()
                    statusFooter(snapshot: snapshot)
                }
                .animation(Theme.Motion.standard, value: viewModel.retainedDataError)
                .animation(Theme.Motion.quick, value: gridFindVisible)
                .onChange(of: viewModel.gridFindRequestGeneration) { _, _ in
                    gridFindVisible = true
                    gridFindFieldFocused = true
                }
                .onChange(of: gridFindText) { _, _ in
                    gridFindMatchOffset = 0
                    launchGridFindCompute()
                }
                .onChange(of: gridFindVisible) { _, _ in
                    launchGridFindCompute()
                }
                .onChange(of: viewModel.tableState) { _, _ in
                    launchGridFindCompute()
                }
                .onChange(of: viewModel.timestampDisplayGeneration) { _, _ in
                    launchGridFindCompute()
                }
                .onChange(of: viewModel.selectedTable?.id) { _, _ in
                    // A new table gets a fresh lens; the pill stays where it
                    // was so repeated investigations keep their placement.
                    // The memo is keyed per page, so entries for other tables
                    // stay cached for fast switching back.
                    gridFindText = ""
                    gridFindMatchOffset = 0
                    cancelGridFindCompute()
                }
                .onChange(of: viewModel.activeContextID) { _, _ in
                    gridFindVisible = false
                    gridFindText = ""
                    gridFindMatchOffset = 0
                    cancelGridFindCompute()
                }
            }
        case .loading:
            VStack(spacing: 0) {
                // The filters in flight stay visible so the user can judge
                // whether a slow query is still worth waiting for. Editing is
                // disabled because the column list only arrives with the rows.
                tableLoadingFilterBar
                Divider()
                ContentUnavailableView {
                    Label("Loading table…", systemImage: "tablecells")
                } description: {
                    if let startedAt = viewModel.tableLoadStartedAt {
                        TimelineView(.periodic(from: .now, by: 0.5)) { context in
                            Text(slowLoadDescription(since: startedAt, now: context.date))
                        }
                    } else {
                        Text("This query is still running.")
                    }
                } actions: {
                    Button("Cancel") { viewModel.cancelTableLoad() }
                        .keyboardShortcut(.cancelAction)
                        .accessibilityIdentifier("cancel-table-load")
                    if viewModel.tableLoadStartedAt != nil {
                        TimelineView(.periodic(from: .now, by: 0.5)) { context in
                            if let startedAt = viewModel.tableLoadStartedAt,
                               context.date.timeIntervalSince(startedAt) >= ExplorerViewModel.slowLoadEscapeDelay {
                                Button("Stop and load without filters") { viewModel.cancelAndLoadWithoutFilters() }
                                    .accessibilityIdentifier("load-without-filters")
                            }
                        }
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .accessibilityIdentifier("loading-table")
        case .empty:
            ContentUnavailableView("This table has no rows", systemImage: "tablecells")
        case let .failed(message):
            ContentUnavailableView {
                Label("Couldn’t load table", systemImage: "exclamationmark.triangle")
            } description: {
                Text(message)
            } actions: {
                Button("Retry") { viewModel.retryCurrentLoad() }
                if viewModel.canRetryWithoutFilters {
                    Button("Retry without filters") { viewModel.retryWithoutFilters() }
                }
            }
        case .idle:
            if viewModel.selectedDatabase == nil, viewModel.selectedTable == nil {
                QuickConnectLandingView(
                    destinations: viewModel.availableQuickConnects,
                    profiles: viewModel.profiles,
                    isOpening: viewModel.quickConnectState == .opening,
                    failureMessage: viewModel.quickConnectFailureMessage,
                    onOpen: { destination in
                        Task { await viewModel.openQuickConnect(destination) }
                    },
                    onChooseDatabase: { presentDatabaseChooser() },
                    onAddConnection: { viewModel.startNewProfile() }
                )
            } else {
                ContentUnavailableView(
                    viewModel.selectedDatabase == nil ? "Choose a database" : "Choose a table",
                    systemImage: "tablecells",
                    description: Text("The sidebar keeps your active tenant visible while you browse its tables.")
                )
            }
        }
    }

    @ViewBuilder
    private func tableOverviewDetail(snapshot: ExplorerTableSnapshot) -> some View {
        switch viewModel.tableOverviewState {
        case let .loaded(overview):
            TableOverviewView(
                overview: overview,
                onRefresh: { viewModel.loadTableOverview() }
            )
        case .loading:
            ContentUnavailableView {
                Label("Loading table overview…", systemImage: "info.circle")
            } description: {
                Text("This query is still running.")
            } actions: {
                Button("Cancel") { viewModel.cancelTableOverview() }
                    .keyboardShortcut(.cancelAction)
                    .accessibilityIdentifier("cancel-table-overview")
            }
        case let .failed(message):
            ContentUnavailableView {
                Label("Couldn’t load table overview", systemImage: "exclamationmark.triangle")
            } description: {
                Text(message)
            } actions: {
                Button("Retry") { viewModel.loadTableOverview() }
            }
        case .idle:
            ContentUnavailableView {
                Label("Table overview is ready", systemImage: "info.circle")
            } description: {
                Text(TableOverviewCopy.idleDescription(tableName: snapshot.table.name))
            } actions: {
                Button("Load Overview") { viewModel.loadTableOverview() }
            }
        case .empty:
            ContentUnavailableView("No overview metadata", systemImage: "info.circle")
        }
    }

    private var tableLoadingFilterBar: some View {
        TableFilterBar(
            viewModel: viewModel,
            columns: [],
            isCellInspectorPresented: activeCellInspector != nil,
            isGridFindVisible: gridFindVisible
        )
            .disabled(true)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
    }

    private func tableToolbar(snapshot: ExplorerTableSnapshot, findMatches: [GridFindMatch]) -> some View {
        let autoReloadPresentation = AutoReloadMenuPresentation(interval: viewModel.autoRefresh.interval)

        return VStack(spacing: 0) {
            TableFilterBar(
                viewModel: viewModel,
                columns: snapshot.columns,
                isCellInspectorPresented: activeCellInspector != nil,
                isGridFindVisible: gridFindVisible
            )
                .padding(.horizontal, 16)
                .padding(.top, 8)
                .padding(.bottom, 8)

            HStack(spacing: 10) {
                // Buttons rather than a Picker: a Picker nested in a Menu
                // renders as its own submenu, which costs an extra hover to
                // reach four values the user can see at a glance. A checkmark
                // on the current size carries the same state.
                Menu {
                    ForEach(ExplorerBrowsePageSize.allCases) { size in
                        Button {
                            viewModel.setBrowsePageSize(size)
                        } label: {
                            if size == viewModel.browsePageSize {
                                Label(size.displayName, systemImage: "checkmark")
                            } else {
                                Text(size.displayName)
                            }
                        }
                    }
                } label: {
                    Text("\(viewModel.browsePageSize.rowCount) / page")
                        .font(.callout.monospacedDigit())
                }
                .menuStyle(.borderedButton)
                .fixedSize()
                .accessibilityLabel("Rows per page")
                .help("Rows per page")

                Divider()
                    .frame(height: 16)

                HStack(spacing: 6) {
                    Button {
                        selectedRowIndexes.removeAll()
                        viewModel.firstPage()
                    } label: {
                        Label("First page", systemImage: "backward.end")
                    }
                    .disabled(snapshot.offset == 0)
                    .help("First page")
                    Button {
                        selectedRowIndexes.removeAll()
                        viewModel.previousPage()
                    } label: {
                        Label("Previous page", systemImage: "chevron.left")
                    }
                    .disabled(snapshot.offset == 0)
                    .help("Previous page")
                    Button {
                        selectedRowIndexes.removeAll()
                        viewModel.nextPage()
                    } label: {
                        Label("Next page", systemImage: "chevron.right")
                    }
                    .disabled(!snapshot.hasMore)
                    .help("Next page")
                }

                Divider()
                    .frame(height: 16)

                Button {
                    selectedRowIndexes.removeAll()
                    viewModel.refreshTable()
                } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
                }
                .help("Reload the current page (⌘R)")

                if viewModel.isTableRefreshInFlight {
                    Button {
                        viewModel.cancelTableLoad()
                    } label: {
                        Label("Stop", systemImage: "stop.fill")
                    }
                    .help("Cancel the running query")
                    .accessibilityIdentifier("cancel-table-load")
                }

                Menu {
                    ForEach(autoReloadPresentation.options) { option in
                        Button {
                            viewModel.setAutoRefreshInterval(option.interval)
                        } label: {
                            autoRefreshMenuItem(
                                title: option.title,
                                selected: option.isSelected
                            )
                        }
                    }
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: "arrow.triangle.2.circlepath")
                        Text(autoReloadPresentation.label)
                    }
                }
                .menuStyle(.borderedButton)
                .fixedSize()
                .accessibilityLabel("Auto-reload interval")
                .help("Reload the current page automatically; pauses while editing, querying, or the window is hidden")
                .accessibilityIdentifier("auto-refresh-menu")

                Spacer()

                if gridFindVisible {
                    GridFindPill(
                        text: $gridFindText,
                        countText: GridFind.countText(
                            current: gridFindMatchOffset,
                            total: findMatches.count,
                            query: gridFindText
                        ),
                        hasMatches: !findMatches.isEmpty,
                        onNext: {
                            moveGridFind(by: 1, matches: findMatches)
                        },
                        onPrevious: {
                            moveGridFind(by: -1, matches: findMatches)
                        },
                        onClear: {
                            gridFindText = ""
                            gridFindMatchOffset = 0
                        },
                        onClose: { closeGridFind() },
                        fieldFocused: $gridFindFieldFocused
                    )
                    .transition(.opacity)
                } else {
                    Button {
                        gridFindVisible = true
                        gridFindFieldFocused = true
                    } label: {
                        Label("Find in page", systemImage: "magnifyingglass")
                    }
                    .help("Find in page (⌘F)")
                    .accessibilityIdentifier("toggle-grid-find")
                }

                Button {
                    viewModel.toggleScratchpad()
                } label: {
                    Label("Scratchpad", systemImage: "clipboard")
                }
                .help("Toggle investigation scratchpad (⇧⌘Y)")
                .accessibilityIdentifier("toggle-scratchpad")
                exportMenu(snapshot: snapshot)
            }
            .labelStyle(.iconOnly)
            .controlSize(.small)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
        .background(.bar)
        .accessibilityIdentifier("table-toolbar")
    }

    @ViewBuilder
    private var cellEditStatus: some View {
        switch viewModel.cellEditState {
        case .working:
            HStack(spacing: 6) {
                ProgressView()
                    .controlSize(.small)
                Text("Saving cell…")
            }
            .font(.caption)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier("cell-edit-saving")
        case let .succeeded(message):
            HStack(spacing: 6) {
                Image(systemName: "checkmark.circle.fill")
                Text(message)
            }
                .font(.caption)
                .foregroundStyle(.green)
                .accessibilityIdentifier("cell-edit-saved")
        case .idle, .failed, .needsConfirmation:
            EmptyView()
        }
    }

    private func rowRangeLabel(_ snapshot: ExplorerTableSnapshot) -> String {
        guard !snapshot.cells.isEmpty else { return "No matching rows" }
        return "Rows \(snapshot.offset + 1)–\(snapshot.offset + snapshot.cells.count)"
    }

    private func retainedDataBanner(message: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(.orange)
            Text(message)
                .font(.footnote)
                .lineLimit(2)
            Spacer()
            Button("Retry") { viewModel.retryCurrentLoad() }
                .controlSize(.small)
            Button {
                viewModel.dismissRetainedDataError()
            } label: {
                Image(systemName: "xmark")
                    .font(.caption.weight(.semibold))
            }
            .buttonStyle(.plain)
            .foregroundStyle(.secondary)
            .accessibilityLabel("Dismiss error")
            .help("Dismiss this error; the displayed page is kept.")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .background(Theme.Status.warning.opacity(0.12), in: RoundedRectangle(cornerRadius: Theme.Radius.field, style: .continuous))
        .padding(.horizontal, 16)
        .padding(.top, 6)
        .transition(.move(edge: .top).combined(with: .opacity))
        .accessibilityIdentifier("retained-data-error-banner")
    }

    private func statusFooter(snapshot: ExplorerTableSnapshot) -> some View {
        HStack(spacing: 12) {
            HStack(spacing: 4) {
                Text(rowRangeLabel(snapshot))
                if let total = viewModel.rowCountState.footerText {
                    Text(total)
                        .monospacedDigit()
                        .foregroundStyle(.tertiary)
                        .help(viewModel.rowCountState.helpText ?? "")
                        .accessibilityIdentifier("status-footer-row-count")
                }
                if viewModel.rowCountState.offersExactCount {
                    Button {
                        viewModel.requestExactRowCount()
                    } label: {
                        if viewModel.isResolvingExactCount {
                            Text("Counting…")
                        } else {
                            Text("Get exact count")
                        }
                    }
                    .buttonStyle(.link)
                    .disabled(viewModel.isResolvingExactCount)
                    .help("Measure the exact rows these filters match. Large tables may take a few seconds.")
                    .accessibilityIdentifier("status-footer-exact-count")
                }
            }
            .animation(Theme.Motion.quick, value: viewModel.rowCountState)
            if selectedRowIndexes.count > 1 {
                Text("\(selectedRowIndexes.count) selected")
            }
            filterSummary
            sortSummary
            Spacer()
            cellEditStatus
            autoRefreshSummary()
            snapshotFreshness(snapshot.loadedAt)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .padding(.horizontal, 16)
        .padding(.vertical, 5)
        .background(.bar)
        .accessibilityIdentifier("status-footer")
    }

    @ViewBuilder
    private var filterSummary: some View {
        let enabledCount = viewModel.filterRows.filter(\.isEnabled).count
        if enabledCount > 0 {
            Label(
                enabledCount == 1 ? "1 filter" : "\(enabledCount) filters",
                systemImage: "line.3.horizontal.decrease.circle"
            )
            .help("Active filters narrow the displayed rows; edit them in the bar above the grid.")
        }
    }

    @ViewBuilder
    private var sortSummary: some View {
        if !viewModel.sortColumn.isEmpty {
            Label(
                viewModel.sortScope == .database
                    ? viewModel.sortColumn
                    : "\(viewModel.sortColumn) (page)",
                systemImage: viewModel.sortDirection == .ascending ? "arrow.up" : "arrow.down"
            )
            .help(
                viewModel.sortScope == .database
                    ? "Sorted by \(viewModel.sortColumn), \(viewModel.sortDirection == .ascending ? "ascending" : "descending") across the database"
                    : "Sorted by \(viewModel.sortColumn), \(viewModel.sortDirection == .ascending ? "ascending" : "descending") within the current page only"
            )
        }
    }

    @ViewBuilder
    private func autoRefreshSummary() -> some View {
        if let interval = viewModel.autoRefresh.interval {
            ReloadFeedbackView(
                interval: interval,
                isInFlight: viewModel.isTableRefreshInFlight,
                autoRefresh: viewModel.autoRefresh,
                cycleStartedAt: viewModel.autoRefreshCycleStartedAt,
                onStop: { viewModel.setAutoRefreshInterval(nil) }
            )
            .help("The current page reloads automatically, including 5 minutes in the background. Press the × to stop it.")
        }
    }

    @ViewBuilder
    private func autoRefreshMenuItem(title: String, selected: Bool) -> some View {
        HStack {
            Text(title)
            Spacer(minLength: 18)
            if selected { Image(systemName: "checkmark") }
        }
    }

    private func snapshotFreshness(_ loadedAt: Date?) -> some View {
        TimelineView(.periodic(from: .now, by: 15)) { context in
            Label(
                freshnessText(from: loadedAt, now: context.date),
                systemImage: "clock.arrow.circlepath"
            )
        }
    }

    private func freshnessText(from loadedAt: Date?, now: Date) -> String {
        guard let loadedAt else { return "Snapshot unavailable" }
        guard now.timeIntervalSince(loadedAt) >= 10 else { return "Updated just now" }
        return "Updated \(Self.relativeFreshnessFormatter.localizedString(for: loadedAt, relativeTo: now))"
    }

    /// Loading-pane copy for the slow-filter escape. Under the delay it reads
    /// like the old static line; past it, it names the elapsed time and
    /// points at the saved filters as the likely cause.
    private func slowLoadDescription(since startedAt: Date, now: Date) -> String {
        let elapsed = Int(now.timeIntervalSince(startedAt))
        guard elapsed >= Int(ExplorerViewModel.slowLoadEscapeDelay) else {
            return "This query is still running."
        }
        return "Still running after \(elapsed)s. The saved filters may be slow — you can stop and load without them."
    }

    private static let relativeFreshnessFormatter: RelativeDateTimeFormatter = {
        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .abbreviated
        return formatter
    }()

    @MainActor
    private func presentCellInspector(
        snapshot: ExplorerTableSnapshot,
        row: Int,
        column: Int,
        readOnly: Bool,
        readOnlyMessage: String?
    ) {
        guard snapshot.cells.indices.contains(row), snapshot.columns.indices.contains(column) else { return }
        // Lazily drop inspector entries for closed tabs. Identifiers are never
        // recycled, so a stale entry is only a small leak, not a correctness
        // risk; pruning here keeps the body free of another observer.
        let liveTabs = Set(viewModel.contexts.map(\.id))
        cellInspectors = cellInspectors.filter { liveTabs.contains($0.key) }
        let canTargetRow = snapshot.columns.contains(where: \.isPrimaryKey)
        let cell = snapshot.cells[row][column]
        let valueLooksTruncated = cell.isPreviewLikelyTruncated
        let loadFullValue: (@MainActor () async throws -> String)?
        if canTargetRow && valueLooksTruncated {
            loadFullValue = { [viewModel] in
                try await viewModel.readFullCellValue(row: row, column: column)
            }
        } else {
            loadFullValue = nil
        }
        let explorerColumn = snapshot.columns[column]
        var timestampPreview: ((String) -> String?)?
        if
            let kind = TimestampFormatter.kind(ofColumnType: explorerColumn.type),
            let table = viewModel.loadedSnapshot?.table, !cell.isNull
        {
            timestampPreview = { [viewModel] raw in
                TimestampFormatter().render(
                    rawValue: raw,
                    columnKind: kind,
                    interpretation: viewModel.effectiveTimestampInterpretation(forColumn: explorerColumn.name, ofTable: table),
                    mode: .local
                )
            }
        }
        cellInspectors[viewModel.activeContextID] = CellInspectorPresentation(
            contextID: viewModel.activeContextID,
            tableID: snapshot.table.id,
            row: row,
            column: column,
            columnName: snapshot.columns[column].name,
            value: cell.displayText,
            readOnly: readOnly,
            readOnlyMessage: readOnlyMessage,
            loadFullValue: loadFullValue,
            timestampPreview: timestampPreview
        )
        // Auto-refresh must not swap the page underneath an open editor:
        // row indexes would go stale while the modal is up.
        viewModel.isCellEditorPresentedForAutoRefresh = true
    }

    private var selectedProfile: ExplorerProfile? {
        viewModel.profiles.first { $0.id == viewModel.selectedProfileID }
    }

    @ViewBuilder
    private func exportMenu(snapshot: ExplorerTableSnapshot) -> some View {
        Menu {
            Section("Copy selected rows") {
                Button("Copy as JSON") {
                    performExport(snapshot: snapshot, format: .json, includePrimaryKey: true, saveToFile: false)
                }
                Button("Copy as CSV") {
                    performExport(snapshot: snapshot, format: .csv, includePrimaryKey: true, saveToFile: false)
                }
                Button("Copy as INSERT SQL") {
                    performExport(snapshot: snapshot, format: .insertSQL, includePrimaryKey: true, saveToFile: false)
                }
                Button("Copy as INSERT SQL (omit primary-key columns)") {
                    performExport(snapshot: snapshot, format: .insertSQL, includePrimaryKey: false, saveToFile: false)
                }
            }
            .disabled(selectedRowIndexes.isEmpty)
            Divider()
            Section("Save selected rows") {
                Button("Export JSON…") {
                    performExport(snapshot: snapshot, format: .json, includePrimaryKey: true, saveToFile: true)
                }
                Button("Export CSV…") {
                    performExport(snapshot: snapshot, format: .csv, includePrimaryKey: true, saveToFile: true)
                }
                Button("Export INSERT SQL…") {
                    performExport(snapshot: snapshot, format: .insertSQL, includePrimaryKey: true, saveToFile: true)
                }
                Button("Export INSERT SQL (omit primary-key columns)…") {
                    performExport(snapshot: snapshot, format: .insertSQL, includePrimaryKey: false, saveToFile: true)
                }
            }
            .disabled(selectedRowIndexes.isEmpty)
            Divider()
            copyCurrentViewSQLSection()
            Divider()
            copyCreateTableSQLSection(for: snapshot.table)
            Divider()
            completeTableExportSection(for: snapshot.table)
        } label: {
            Label(exportMenuTitle, systemImage: "square.and.arrow.up")
        }
        .menuStyle(.borderedButton)
        .accessibilityIdentifier("table-export-menu")
        .help("Export selected rows or the full table")
    }

    private var exportMenuTitle: String {
        guard !selectedRowIndexes.isEmpty else { return "Export" }
        guard let columnIndexes = columnSelection.exportColumnIndexes else {
            return "Export (\(selectedRowIndexes.count))"
        }
        return "Export (\(selectedRowIndexes.count) rows, \(columnIndexes.count) cols)"
    }

    @ViewBuilder
    private func copyCreateTableSQLSection(for table: ExplorerTable) -> some View {
        Section("Table definition") {
            Button("Copy CREATE TABLE SQL") {
                copyCreateTableSQL(table: table)
            }
            .accessibilityIdentifier("copy-create-table-sql-\(table.id)")
        }
    }

    @ViewBuilder
    private func copyCurrentViewSQLSection() -> some View {
        Section("Current view") {
            Button("Copy SQL for current view") {
                copyCurrentViewSQL()
            }
            .accessibilityIdentifier("copy-current-view-sql")
        }
    }

    @MainActor
    private func copyCurrentViewSQL() {
        Task { @MainActor in
            do {
                guard let sql = try await viewModel.currentViewSQL() else { return }
                NSPasteboard.general.clearContents()
                guard NSPasteboard.general.setString(sql, forType: .string) else {
                    throw ExplorerClientError.operation(message: "The current-view SQL could not be copied to the clipboard.")
                }
                createTableSQLNotice = CompleteExportNotice(
                    title: "Current-view SQL copied",
                    message: "Copied the SQL for the current table view to the clipboard."
                )
            } catch {
                createTableSQLNotice = CompleteExportNotice(
                    title: "Couldn’t copy current-view SQL",
                    message: error.localizedDescription
                )
            }
        }
    }

    @MainActor
    private func copyTableName(_ table: ExplorerTable) {
        TableNameClipboard.copyTableName(table.name)
    }

    @MainActor
    private func copyCreateTableSQL(table: ExplorerTable) {
        Task { @MainActor in
            do {
                let sql = try await viewModel.createTableSQL(for: table)
                NSPasteboard.general.clearContents()
                guard NSPasteboard.general.setString(sql, forType: .string) else {
                    throw ExplorerClientError.operation(message: "The CREATE TABLE SQL could not be copied to the clipboard.")
                }
                createTableSQLNotice = CompleteExportNotice(
                    title: "CREATE TABLE SQL copied",
                    message: "Copied the CREATE TABLE statement for \(table.name) to the clipboard."
                )
            } catch {
                createTableSQLNotice = CompleteExportNotice(
                    title: "Couldn’t copy CREATE TABLE SQL",
                    message: error.localizedDescription
                )
            }
        }
    }

    @ViewBuilder
    private func completeTableExportSection(for table: ExplorerTable) -> some View {
        Section("Full table export") {
            ForEach(CompleteTableExportFormat.allCases) { format in
                Button("Export \(format.title)…") {
                    beginCompleteTableExport(table: table, format: format)
                }
            }
        }
    }

    @MainActor
    private func makeExportContextMenu(
        snapshot: ExplorerTableSnapshot,
        selectedRows: IndexSet
    ) -> NSMenu? {
        guard !selectedRows.isEmpty else { return nil }
        let columnIndexes = columnSelection.exportColumnIndexes
        let menu = NSMenu(title: "Export selected rows")
        menu.autoenablesItems = false
        let rowTitle = "\(selectedRows.count) selected row\(selectedRows.count == 1 ? "" : "s")"
        let headingTitle = columnIndexes.map { "Export \(rowTitle) × \($0.count) column\($0.count == 1 ? "" : "s")" }
            ?? "Export \(rowTitle)"
        let heading = NSMenuItem(title: headingTitle, action: nil, keyEquivalent: "")
        heading.isEnabled = false
        menu.addItem(heading)
        menu.addItem(.separator())
        addExportMenuItem(to: menu, title: "Copy as JSON") {
            self.performExport(snapshot: snapshot, selectedRows: selectedRows, columnIndexes: columnIndexes, format: .json, includePrimaryKey: true, saveToFile: false)
        }
        addExportMenuItem(to: menu, title: "Copy as CSV") {
            self.performExport(snapshot: snapshot, selectedRows: selectedRows, columnIndexes: columnIndexes, format: .csv, includePrimaryKey: true, saveToFile: false)
        }
        addExportMenuItem(to: menu, title: "Copy as INSERT SQL") {
            self.performExport(snapshot: snapshot, selectedRows: selectedRows, columnIndexes: columnIndexes, format: .insertSQL, includePrimaryKey: true, saveToFile: false)
        }
        addExportMenuItem(to: menu, title: "Copy as INSERT SQL (omit primary-key columns)") {
            self.performExport(snapshot: snapshot, selectedRows: selectedRows, columnIndexes: columnIndexes, format: .insertSQL, includePrimaryKey: false, saveToFile: false)
        }
        menu.addItem(.separator())
        addExportMenuItem(to: menu, title: "Export JSON…") {
            self.performExport(snapshot: snapshot, selectedRows: selectedRows, columnIndexes: columnIndexes, format: .json, includePrimaryKey: true, saveToFile: true)
        }
        addExportMenuItem(to: menu, title: "Export CSV…") {
            self.performExport(snapshot: snapshot, selectedRows: selectedRows, columnIndexes: columnIndexes, format: .csv, includePrimaryKey: true, saveToFile: true)
        }
        addExportMenuItem(to: menu, title: "Export INSERT SQL…") {
            self.performExport(snapshot: snapshot, selectedRows: selectedRows, columnIndexes: columnIndexes, format: .insertSQL, includePrimaryKey: true, saveToFile: true)
        }
        addExportMenuItem(to: menu, title: "Export INSERT SQL (omit primary-key columns)…") {
            self.performExport(snapshot: snapshot, selectedRows: selectedRows, columnIndexes: columnIndexes, format: .insertSQL, includePrimaryKey: false, saveToFile: true)
        }
        return menu
    }

    @MainActor
    private func makeHeaderMenu(snapshot: ExplorerTableSnapshot, columnName: String) -> NSMenu? {
        guard let columnIndex = snapshot.columns.firstIndex(where: { $0.name == columnName }) else { return nil }
        let menu = NSMenu(title: columnName)
        menu.autoenablesItems = false
        let isSortedColumn = viewModel.sortColumn == columnName
        let isDatabase = isSortedColumn && viewModel.sortScope == .database
        let isLocal = isSortedColumn && viewModel.sortScope == .currentPage
        addMenuItem(to: menu, title: "Sort Database Ascending", state: isDatabase && viewModel.sortDirection == .ascending ? .on : .off) {
            self.viewModel.applyDatabaseSort(column: columnName, direction: .ascending)
        }
        addMenuItem(to: menu, title: "Sort Database Descending", state: isDatabase && viewModel.sortDirection == .descending ? .on : .off) {
            self.viewModel.applyDatabaseSort(column: columnName, direction: .descending)
        }
        menu.addItem(.separator())
        let canSortLocally = LocalPageSort.canSortLocally(cells: snapshot.cells, column: columnIndex)
        addMenuItem(to: menu, title: "Sort Current Page Ascending", state: isLocal && viewModel.sortDirection == .ascending ? .on : .off, enabled: canSortLocally) {
            self.viewModel.applyLocalSort(column: columnName, direction: .ascending)
        }
        addMenuItem(to: menu, title: "Sort Current Page Descending", state: isLocal && viewModel.sortDirection == .descending ? .on : .off, enabled: canSortLocally) {
            self.viewModel.applyLocalSort(column: columnName, direction: .descending)
        }
        menu.addItem(.separator())
        addMenuItem(to: menu, title: "Clear Sort", enabled: isSortedColumn) {
            self.viewModel.clearSort()
        }
        menu.addItem(.separator())
        addMenuItem(
            to: menu,
            title: "Select Column",
            state: columnSelection.indexes.contains(columnIndex) ? .on : .off
        ) {
            self.columnSelection = self.columnSelection.applying(.replace, to: columnIndex)
        }
        addMenuItem(to: menu, title: "Clear Column Selection", enabled: !columnSelection.isEmpty) {
            self.clearColumnSelection()
        }
        menu.addItem(.separator())
        addMenuItem(to: menu, title: "Copy Column Name") {
            self.copyColumnName(columnName)
        }
        appendTimestampSection(to: menu, snapshot: snapshot, columnName: columnName)
        return menu
    }

    @MainActor
    private func copyColumnName(_ columnName: String) {
        ColumnHeaderClipboard.copyColumnName(columnName)
    }

    @MainActor
    private func appendTimestampSection(to menu: NSMenu, snapshot: ExplorerTableSnapshot, columnName: String) {
        guard let table = viewModel.loadedSnapshot?.table else { return }
        guard TimestampFormatter.kind(ofColumnType: snapshot.columns.first(where: { $0.name == columnName })?.type ?? "") != nil else {
            return
        }
        menu.addItem(.separator())
        let currentMode = viewModel.effectiveTimestampMode(forColumn: columnName, ofTable: table)
        for mode in TimestampDisplayMode.allCases {
            let action = ExportMenuActionTarget(action: { [weak viewModel] in
                viewModel?.setTimestampMode(mode, forColumn: columnName, ofTable: table)
                viewModel?.bumpTimestampDisplayGeneration()
            })
            let item = NSMenuItem(title: mode.displayName, action: #selector(ExportMenuActionTarget.invoke(_:)), keyEquivalent: "")
            item.target = action
            item.representedObject = action
            item.state = currentMode == mode ? .on : .off
            menu.addItem(item)
        }

        menu.addItem(.separator())

        let resetAction = ExportMenuActionTarget(action: { [weak viewModel] in
            viewModel?.setTimestampMode(nil, forColumn: columnName, ofTable: table)
            viewModel?.bumpTimestampDisplayGeneration()
        })
        let resetItem = NSMenuItem(
            title: "Use global default",
            action: #selector(ExportMenuActionTarget.invoke(_:)),
            keyEquivalent: ""
        )
        resetItem.target = resetAction
        resetItem.representedObject = resetAction
        menu.addItem(resetItem)
    }

    @MainActor
    private func makeHeaderContextMenu(snapshot: ExplorerTableSnapshot, columnName: String) -> NSMenu? {
        makeHeaderMenu(snapshot: snapshot, columnName: columnName)
    }

    @MainActor
    private func makeCellContextMenu(
        snapshot: ExplorerTableSnapshot,
        row: Int,
        column: Int,
        selectedRows: IndexSet
    ) -> NSMenu? {
        guard snapshot.cells.indices.contains(row), snapshot.columns.indices.contains(column) else { return nil }
        let explorerColumn = snapshot.columns[column]
        let cell = snapshot.cells[row][column]
        let menu = NSMenu(title: "Cell actions")
        menu.autoenablesItems = false

        if cell.isNull {
            addCellFilterItem(to: menu, row: row, column: column, title: "Filter: Is null", action: .isNull)
            addCellFilterItem(to: menu, row: row, column: column, title: "Filter: Is not null", action: .isNotNull)
        } else {
            for filterOperator in CellFilterActions.cellValueOperators(for: explorerColumn) {
                let title: String
                switch filterOperator {
                case .equal: title = "Filter = this value"
                case .notEqual: title = "Filter ≠ this value"
                default: title = "Filter (\(filterOperator.displayName)) this value"
                }
                addCellFilterItem(to: menu, row: row, column: column, title: title, action: filterOperator)
            }
        }

        menu.addItem(.separator())
        addMenuItem(
            to: menu,
            title: "Add to scratchpad",
            action: {
                self.viewModel.addToScratchpad(snapshot: snapshot, row: row, column: column)
            }
        )
        addMenuItem(
            to: menu,
            title: "Copy as filter clause",
            action: {
                self.copyAsFilterClause(columnName: explorerColumn.name, rawValue: cell.isNull ? nil : cell.displayText)
            }
        )

        if TimestampFormatter.kind(ofColumnType: explorerColumn.type) != nil, !cell.isNull,
           let table = viewModel.loadedSnapshot?.table {
            let rawValue = cell.displayText
            let columnName = explorerColumn.name
            addMenuItem(
                to: menu,
                title: "Copy as local ISO",
                action: {
                    let interpretation = self.viewModel.effectiveTimestampInterpretation(
                        forColumn: columnName,
                        ofTable: table
                    )
                    let iso = TimestampFormatter().localISORawValue(rawValue, interpretation: interpretation)
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(iso ?? rawValue, forType: .string)
                }
            )
        }

        let hasPrimaryKey = snapshot.columns.contains(where: \.isPrimaryKey)
        if viewModel.isCellEditingAllowed, hasPrimaryKey {
            let rowsToDelete = selectedRows.contains(row) ? selectedRows : IndexSet(integer: row)
            menu.addItem(.separator())
            addMenuItem(
                to: menu,
                title: rowsToDelete.count == 1 ? "Delete Row" : "Delete \(rowsToDelete.count) Rows",
                action: {
                    Task { @MainActor in await self.viewModel.requestRowDeleteConfirmation(rowsToDelete) }
                }
            )
        }

        return menu
    }

    @MainActor
    private func addCellFilterItem(
        to menu: NSMenu,
        row: Int,
        column: Int,
        title: String,
        action filterOperator: ExplorerTableFilterOperator
    ) {
        guard
            let explorerColumn = viewModel.loadedSnapshot?.columns[safe: column],
            let cell = viewModel.loadedSnapshot?.cells[safe: row]?[safe: column],
            let rowAction = CellFilterActions.filterRow(
                column: explorerColumn,
                operator: filterOperator,
                rawValue: cell.isNull ? nil : cell.displayText
            )
        else { return }

        addMenuItem(to: menu, title: title) {
            // A bounded preview must never become a filter value. Resolve the
            // complete canonical value through the same primary-key-targeted
            // read the inspector uses; on failure keep the visible preview so
            // the user still gets a usable (if narrower) filter.
            if cell.isPreviewLikelyTruncated {
                Task { @MainActor in
                    var resolved = rowAction
                    if
                        let full = try? await self.viewModel.readFullCellValue(row: row, column: column),
                        full != "NULL"
                    {
                        resolved = CellFilterRowAction(column: resolved.column, operator: resolved.operator, value: full)
                    }
                    self.viewModel.addCellFilter(resolved)
                }
                return
            }
            self.viewModel.addCellFilter(rowAction)
        }
    }

    @MainActor
    private func copyAsFilterClause(columnName: String, rawValue: String?) {
        let clause = CellFilterActions.sqlClause(columnName: columnName, rawValue: rawValue)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(clause, forType: .string)
    }

    @MainActor
    private func addMenuItem(
        to menu: NSMenu,
        title: String,
        action: @escaping @MainActor () -> Void
    ) {
        addMenuItem(to: menu, title: title, state: .off, enabled: true, action: action)
    }

    private func addMenuItem(
        to menu: NSMenu,
        title: String,
        state: NSControl.StateValue = .off,
        enabled: Bool = true,
        action: @escaping @MainActor () -> Void
    ) {
        let target = ExportMenuActionTarget(action: action)
        let item = NSMenuItem(title: title, action: #selector(ExportMenuActionTarget.invoke(_:)), keyEquivalent: "")
        item.target = target
        item.representedObject = target
        item.state = state
        item.isEnabled = enabled
        menu.addItem(item)
    }

    @MainActor
    private func addExportMenuItem(
        to menu: NSMenu,
        title: String,
        action: @escaping @MainActor () -> Void
    ) {
        let target = ExportMenuActionTarget(action: action)
        let item = NSMenuItem(title: title, action: #selector(ExportMenuActionTarget.invoke(_:)), keyEquivalent: "")
        item.target = target
        // NSMenuItem does not otherwise retain an arbitrary action target for
        // the lifetime of a dynamically created menu.
        item.representedObject = target
        menu.addItem(item)
    }

    @MainActor
    private func performExport(
        snapshot: ExplorerTableSnapshot,
        format: TableExportFormat,
        includePrimaryKey: Bool,
        saveToFile: Bool
    ) {
        performExport(
            snapshot: snapshot,
            selectedRows: selectedRowIndexes,
            columnIndexes: columnSelection.exportColumnIndexes,
            format: format,
            includePrimaryKey: includePrimaryKey,
            saveToFile: saveToFile
        )
    }

    @MainActor
    private func performExport(
        snapshot: ExplorerTableSnapshot,
        selectedRows: IndexSet,
        columnIndexes: IndexSet?,
        format: TableExportFormat,
        includePrimaryKey: Bool,
        saveToFile: Bool
    ) {
        do {
            let content = try TableRowExporter.render(
                snapshot: snapshot,
                selectedRows: selectedRows,
                format: format,
                options: TableExportOptions(includeAutoIncrementPrimaryKey: includePrimaryKey),
                columnIndexes: columnIndexes
            )
            if saveToFile {
                saveExport(content: content, snapshot: snapshot, format: format)
            } else {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(content, forType: .string)
            }
        } catch {
            let alert = NSAlert(error: error)
            alert.alertStyle = .warning
            alert.runModal()
        }
    }

    @MainActor
    private func saveExport(content: String, snapshot: ExplorerTableSnapshot, format: TableExportFormat) {
        let panel = NSSavePanel()
        panel.title = "Export selected rows"
        panel.nameFieldStringValue = "\(snapshot.table.name).\(format.fileExtension)"
        if let type = UTType(filenameExtension: format.fileExtension) {
            panel.allowedContentTypes = [type]
        }
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            try content.write(to: url, atomically: true, encoding: .utf8)
        } catch {
            let alert = NSAlert(error: error)
            alert.alertStyle = .warning
            alert.runModal()
        }
    }

    @MainActor
    private func beginCompleteTableExport(table: ExplorerTable, format: CompleteTableExportFormat) {
        let panel = NSSavePanel()
        panel.title = "Export full table"
        panel.message = "Rows will be read in bounded pages and written directly to disk."
        panel.nameFieldStringValue = "\(table.name).\(format.fileExtension)"
        if let type = UTType(filenameExtension: format.fileExtension) ?? UTType(format.contentTypeIdentifier) {
            panel.allowedContentTypes = [type]
        }
        guard panel.runModal() == .OK, let url = panel.url else { return }
        viewModel.exportCompleteTable(table: table, format: format, destination: url)
    }
}

@MainActor
private final class ExportMenuActionTarget: NSObject {
    private let action: @MainActor () -> Void

    init(action: @escaping @MainActor () -> Void) {
        self.action = action
    }

    @objc func invoke(_ sender: Any?) {
        action()
    }
}

extension Array {
    subscript(safe index: Int) -> Element? {
        indices.contains(index) ? self[index] : nil
    }
}

@MainActor
private struct TableFilterBar: View {
    @ObservedObject var viewModel: ExplorerViewModel
    let columns: [ExplorerColumn]
    /// Live focus owners that outrank the filter. When either is up, a page
    /// or tab load must not yank the cursor into the filter value input.
    let isCellInspectorPresented: Bool
    let isGridFindVisible: Bool
    @FocusState private var focusedFilterRowID: UUID?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Label("Filters", systemImage: "line.3.horizontal.decrease.circle")
                    .font(.caption.weight(.semibold))
                Text("All enabled rows use AND")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button(allFilterRowsEnabled ? "Uncheck all" : "Check all", systemImage: allFilterRowsEnabled ? "square" : "checkmark.square") {
                    viewModel.setAllFilterRowsEnabled(!allFilterRowsEnabled)
                }
                .controlSize(.small)
                .disabled(viewModel.filterRows.isEmpty)
                .accessibilityIdentifier("toggle-all-filters")
                Button("Add filter", systemImage: "plus") { viewModel.addFilterRow() }
                    .controlSize(.small)
                    .accessibilityIdentifier("add-filter-row")
                Button("Clear filters", systemImage: "xmark.circle") { viewModel.clearFilter() }
                    .controlSize(.small)
                    .accessibilityIdentifier("clear-filters")
                Button("Apply filters", systemImage: "checkmark") { viewModel.applyFilters() }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("apply-filters")
            }

            // Rows are keyed by position, not row ID: every tab owns distinct
            // row IDs, so ID identity tore down and rebuilt each row's AppKit
            // toggle, pop-ups and text field on every tab switch (~100ms).
            // FilterRowView resets its draft when the row it shows changes.
            ForEach(Array(viewModel.filterRows.enumerated()), id: \.offset) { _, row in
                FilterRowView(
                    viewModel: viewModel,
                    row: row,
                    columns: columns,
                    operators: operators(for: row),
                    showsUTCNote: isDatetimeFilterColumn(row.column),
                    focusedFilterRowID: $focusedFilterRowID
                )
            }

            if let message = viewModel.filterValidationMessage {
                Text(message)
                    .font(.caption)
                    .foregroundStyle(Theme.Status.danger)
            }
        }
        .accessibilityIdentifier("table-filter-bar")
        .onChange(of: viewModel.selectedFilterRowID) { _, id in
            focusedFilterRowID = id
        }
        .onAppear {
            requestFilterFocus()
        }
        .onChange(of: viewModel.activeContextID) { _, _ in
            requestFilterFocus()
        }
        .onChange(of: viewModel.selectedTable?.id) { _, _ in
            requestFilterFocus()
        }
    }

    /// Moves keyboard focus into this tab's filter value input on every page
    /// or tab load (fresh mount, cached tab switch, same-tab table change).
    /// Deferred one turn so the load's own focus handling — the tab click,
    /// the AppKit grid claiming first responder as it lays out — and all
    /// synchronous browse-control restores settle first; the deferred read
    /// then sees the destination tab's final row. Read-only O(1): no
    /// view-model writes, no queries, no snapshot comparisons, so tab load
    /// time is unaffected. Same-table pagination and refresh keep the loaded
    /// page in place, so they never reach this path and never steal focus.
    private func requestFilterFocus() {
        guard !isCellInspectorPresented, !isGridFindVisible else { return }
        DispatchQueue.main.async {
            focusedFilterRowID = viewModel.filterRowToFocusOnTabSwitch
        }
    }

    private var allFilterRowsEnabled: Bool {
        !viewModel.filterRows.isEmpty && viewModel.filterRows.allSatisfy(\.isEnabled)
    }

    private func operators(for row: ExplorerFilterRow) -> [ExplorerTableFilterOperator] {
        CellFilterActions.availableOperators(for: columns.first { $0.name == row.column })
    }

    private func isDatetimeFilterColumn(_ name: String) -> Bool {
        guard !name.isEmpty,
              let column = columns.first(where: { $0.name == name }) else { return false }
        return TimestampFormatter.kind(ofColumnType: column.type) != nil
    }
}

/// Inline in-page find control (⌘F) living in the table toolbar row next to
/// Scratchpad and Export. It expands in place — never an overlay — so it can
/// never cover grid content. Extracted so the compiler can type-check it
/// away from the giant shell. Shared by the browse grid and the query
/// results grid, which wires the same lens over its own snapshot.
@MainActor
struct GridFindPill: View {
    @Binding var text: String
    let countText: String
    let hasMatches: Bool
    let onNext: () -> Void
    let onPrevious: () -> Void
    let onClear: () -> Void
    let onClose: () -> Void
    @FocusState.Binding var fieldFocused: Bool

    private var hasQuery: Bool {
        !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass")
                .font(.callout.weight(.semibold))
                .foregroundStyle(Theme.accent)
                .accessibilityHidden(true)
            TextField("Find in page", text: $text)
                .textFieldStyle(.plain)
                .font(.callout)
                .frame(minWidth: 140, idealWidth: 180, maxWidth: 240)
                .focused($fieldFocused)
                .onSubmit { onNext() }
                .onKeyPress(.upArrow) {
                    onPrevious()
                    return .handled
                }
                .onKeyPress(.downArrow) {
                    onNext()
                    return .handled
                }
                .accessibilityIdentifier("grid-find-field")
            if hasQuery {
                Text(countText)
                    .font(.caption)
                    .monospacedDigit()
                    .foregroundStyle(hasMatches ? .secondary : Theme.Status.danger)
                    .accessibilityIdentifier("grid-find-count")
                Button(action: onPrevious) {
                    Image(systemName: "chevron.up")
                        .font(.callout.weight(.semibold))
                        .frame(width: 22, height: 22)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .disabled(!hasMatches)
                .help("Previous match")
                .accessibilityIdentifier("grid-find-previous")
                Button(action: onNext) {
                    Image(systemName: "chevron.down")
                        .font(.callout.weight(.semibold))
                        .frame(width: 22, height: 22)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .disabled(!hasMatches)
                .help("Next match")
                .accessibilityIdentifier("grid-find-next")
                Button(action: onClear) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.callout)
                        .foregroundStyle(.tertiary)
                }
                .buttonStyle(.plain)
                .help("Clear find")
                .accessibilityIdentifier("grid-find-clear")
            }
            Button(action: onClose) {
                Image(systemName: "xmark")
                    .font(.callout.weight(.semibold))
                    .frame(width: 22, height: 22)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .foregroundStyle(.secondary)
            .help("Close find (Esc)")
            .accessibilityIdentifier("grid-find-close")
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 2)
        .background(Theme.neutralWash, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .accessibilityIdentifier("grid-find-pill")
    }
}

/// One row of the filter builder. Extracted so the compiler can type-check
/// it, and so the row owns its own selection presentation.
@MainActor
private struct FilterRowView: View {
    @ObservedObject var viewModel: ExplorerViewModel
    let row: ExplorerFilterRow
    let columns: [ExplorerColumn]
    let operators: [ExplorerTableFilterOperator]
    let showsUTCNote: Bool
    @FocusState.Binding var focusedFilterRowID: UUID?
    /// In-progress value text. Keystrokes stay here without publishing so
    /// typing never invalidates the shell; see `commitDrafts`.
    @State private var textDraft = FilterRowTextDraft()

    private var isSelected: Bool { viewModel.selectedFilterRowID == row.id }

    private var enableLabel: String {
        let target = row.column.isEmpty ? "selected column" : row.column
        return "Enable filter for \(target)"
    }

    var body: some View {
        HStack(spacing: Theme.Space.s) {
            enableToggle
            columnPicker
            operatorPicker
            valueFields
            addButton
            removeButton
        }
        .padding(.vertical, Theme.Space.xs)
        .padding(.horizontal, Theme.Space.s)
        .background(
            isSelected ? Theme.selectionSoft : Color.clear,
            in: RoundedRectangle(cornerRadius: Theme.Radius.field, style: .continuous)
        )
        .overlay(alignment: .leading) {
            Capsule()
                .fill(Theme.accent)
                .frame(width: 2.5)
                .padding(.vertical, 3)
                .opacity(isSelected ? 1 : 0)
        }
        .animation(Theme.Motion.quick, value: isSelected)
        .contentShape(Rectangle())
        .onTapGesture {
            viewModel.selectFilterRow(row.id)
            focusedFilterRowID = row.id
        }
        .accessibilityIdentifier("filter-row-\(row.id.uuidString)")
        .onChange(of: row.id) { _, _ in
            textDraft = FilterRowTextDraft()
        }
    }

    private var enableToggle: some View {
        Toggle("Enable filter", isOn: Binding(
            get: { row.isEnabled },
            set: { viewModel.setFilterRowEnabled(row.id, enabled: $0) }
        ))
        .labelsHidden()
        .accessibilityLabel(enableLabel)
    }

    /// Without a column list (table still loading) a picker would show a blank
    /// selection, so the saved column is shown as plain text instead.
    @ViewBuilder
    private var columnPicker: some View {
        if columns.isEmpty {
            Text(row.column.isEmpty ? "Column" : row.column)
                .lineLimit(1)
                .frame(minWidth: 130, maxWidth: 200, alignment: .leading)
        } else {
            Picker("Column", selection: Binding(
                get: { row.column },
                set: { viewModel.setFilterRowColumn(row.id, column: $0) }
            )) {
                Text("Column").tag("")
                ForEach(columns) { column in Text(column.name).tag(column.name) }
            }
            .labelsHidden()
            .frame(minWidth: 130, maxWidth: 200)
        }
    }

    @ViewBuilder
    private var operatorPicker: some View {
        if columns.isEmpty {
            Text(row.operator.displayName)
                .lineLimit(1)
                .frame(minWidth: 135, maxWidth: 190, alignment: .leading)
        } else {
            Picker("Operator", selection: Binding(
                get: { row.operator },
                set: { viewModel.setFilterRowOperator(row.id, operator: $0) }
            )) {
                ForEach(operators) { operation in
                    Text(operation.displayName).tag(operation)
                }
            }
            .labelsHidden()
            .frame(minWidth: 135, maxWidth: 190)
        }
    }

    @ViewBuilder
    private var valueFields: some View {
        if row.operator.requiresValue {
            VStack(alignment: .leading, spacing: Theme.Space.xxs) {
                HStack(spacing: Theme.Space.xs + 2) {
                    // Value text edits stay in local draft state: publishing
                    // every keystroke to the view model invalidates the whole
                    // shell, which reconciles the thousand-row sidebar list
                    // per character and makes typing lag. Commit points flush
                    // once through the normal setters, so committed state is
                    // identical to per-keystroke publishing.
                    TextField(row.operator == .inList || row.operator == .notInList ? "Values, comma-separated" : row.operator.requiresSecondValue ? "From" : "Value", text: Binding(
                        get: { textDraft.displayValue(committed: row.value) },
                        set: { textDraft.value = $0 }
                    ))
                    .textFieldStyle(.roundedBorder)
                    .focused($focusedFilterRowID, equals: row.id)
                    .onSubmit { commitDrafts(); viewModel.applyFilters() }

                    if row.operator.requiresSecondValue {
                        TextField("To", text: Binding(
                            get: { textDraft.displaySecondValue(committed: row.secondValue) },
                            set: { textDraft.secondValue = $0 }
                        ))
                        .textFieldStyle(.roundedBorder)
                        .onSubmit { commitDrafts(); viewModel.applyFilters() }
                    }
                }
                if showsUTCNote, !textDraft.displayValue(committed: row.value).isEmpty {
                    Text("Entered in local time · applied as UTC")
                        .font(Theme.Typography.caption)
                        .foregroundStyle(.secondary)
                }
            }
            .frame(minWidth: 150, maxWidth: .infinity)
            .onChange(of: focusedFilterRowID) { old, new in
                // Clicking Apply or another control resigns focus first, so a
                // focus-loss flush lands before that control's action runs.
                if old == row.id, new != row.id { commitDrafts() }
            }
            .onChange(of: row.value) { _, _ in
                // A committed change underneath (column/operator reset, Apply
                // reinstall, clear) discards any draft showing stale text. A
                // commit echo carries the just-flushed text, which takeCommit
                // already cleared.
                textDraft.value = nil
            }
            .onChange(of: row.secondValue) { _, _ in
                textDraft.secondValue = nil
            }
        } else {
            Text("No value")
                .font(Theme.Typography.secondary)
                .foregroundStyle(.tertiary)
                .frame(minWidth: 150, maxWidth: .infinity, alignment: .leading)
        }
    }

    /// Flushes an in-progress text edit through the normal setters. No-op
    /// without changes, so focus tours that never typed cost nothing.
    private func commitDrafts() {
        guard let commit = textDraft.takeCommit(row: row) else { return }
        if commit.value != row.value { viewModel.setFilterRowValue(row.id, value: commit.value) }
        if commit.secondValue != row.secondValue {
            viewModel.setFilterRowSecondValue(row.id, value: commit.secondValue)
        }
    }

    private var addButton: some View {
        Button {
            viewModel.addFilterRow()
        } label: {
            Image(systemName: "plus.circle")
        }
        .buttonStyle(.borderless)
        .help("Add another filter row")
        .accessibilityLabel("Add another filter row")
    }

    private var removeButton: some View {
        Button {
            viewModel.removeFilterRow(row.id)
        } label: {
            Image(systemName: "minus.circle")
        }
        .buttonStyle(.borderless)
        .help("Remove this filter row")
        .accessibilityLabel("Remove filter row")
    }
}

@MainActor
struct DatabaseChooserView: View {
    @ObservedObject var viewModel: ExplorerViewModel
    @Binding var isPresented: Bool
    @FocusState private var isSearchFocused: Bool
    @State private var highlightedDatabaseID: String?

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Choose Database")
                        .font(.title2.bold())
                    if let profile = selectedProfile {
                        Text(profile.name)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                }
                Spacer()
                Button("Done") { commitHighlightedDatabase() }
                    .keyboardShortcut(.defaultAction)
            }
            .padding(20)

            Divider()

            HStack(spacing: 8) {
                TextField("Search databases", text: $viewModel.databaseSearchText)
                    .textFieldStyle(.roundedBorder)
                    .focused($isSearchFocused)
                    // TextField consumes arrow keys for caret movement before
                    // the container's onMoveCommand can see them. Focus never
                    // leaves this field, so it handles every arrow press; a
                    // focused List would consume later arrows and strand the
                    // highlight.
                    .onKeyPress(.upArrow) {
                        moveHighlight(.up)
                        return .handled
                    }
                    .onKeyPress(.downArrow) {
                        moveHighlight(.down)
                        return .handled
                    }
                    .onChange(of: viewModel.databaseSearchText) { _, _ in
                        viewModel.startDatabaseSearch(refresh: false, debounce: true)
                    }
                    .accessibilityIdentifier("database-search")
                Button {
                    viewModel.reloadDatabases()
                } label: {
                    Label("Reload database list for this connection", systemImage: "arrow.clockwise")
                }
                .labelStyle(.iconOnly)
                .help("Reload database list for this connection")
            }
            .padding(16)

            databaseResults
        }
        .frame(minWidth: 520, idealWidth: 640, minHeight: 460, idealHeight: 620)
        .onMoveCommand { direction in
            guard let direction = DatabaseChooserMoveDirection(direction) else { return }
            moveHighlight(direction)
        }
        .onSubmit {
            commitHighlightedDatabase()
        }
        .onChange(of: keyboardDatabaseIDs) { _, _ in
            // A debounced search can replace the catalog while the chooser is
            // open. Do not leave a preview pointing at an invisible database.
            highlightedDatabaseID = DatabaseChooserKeyboardNavigation.retainedSelection(
                currentID: highlightedDatabaseID,
                in: chooserDatabases
            )
        }
        .onAppear {
            highlightedDatabaseID = viewModel.selectedDatabase?.id
            isSearchFocused = true
            if viewModel.databasesState == .idle {
                viewModel.startDatabaseSearch(refresh: false)
            }
        }
    }

    @ViewBuilder
    private var databaseResults: some View {
        switch viewModel.databasesState {
        case .idle, .loading:
            Spacer()
            ProgressView("Loading databases…")
            Spacer()
        case .empty:
            if viewModel.recentDatabases.isEmpty {
                Spacer()
                ContentUnavailableView("No databases found", systemImage: "cylinder")
                Spacer()
            } else {
                databaseList(normalDatabases: [])
            }
        case let .failed(message):
            Spacer()
            RetryRow(message: message) { viewModel.startDatabaseSearch(refresh: true) }
                .padding(.horizontal, 20)
            Spacer()
        case let .loaded(databases):
            VStack(spacing: 0) {
                if viewModel.databaseCatalogHasMore {
                    Label("Showing the supported first 5,000 databases. Filter to narrow the list.", systemImage: "magnifyingglass")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 16)
                        .padding(.vertical, 8)
                }
                databaseList(normalDatabases: databases.filter { database in
                    !viewModel.recentDatabases.contains(database)
                })
            }
        }
    }

    private func databaseList(normalDatabases: [ExplorerDatabase]) -> some View {
        // Database rows are controls, not selection-only list rows. This keeps
        // mouse and trackpad activation identical to Return.
        ScrollViewReader { proxy in
            List {
                if !viewModel.recentDatabases.isEmpty {
                    Section("Recently Used") {
                        ForEach(viewModel.recentDatabases) { database in
                            databaseRow(database)
                        }
                    }
                }
                if !normalDatabases.isEmpty {
                    Section("All Databases") {
                        ForEach(normalDatabases) { database in
                            databaseRow(database)
                        }
                    }
                }
            }
            .listStyle(.inset)
            .onChange(of: highlightedDatabaseID) { _, newValue in
                // Keyboard moves must bring the highlighted row into view.
                // Focus stays in the search field, so this is the only path
                // that keeps the highlight visible.
                guard let newValue else { return }
                proxy.scrollTo(newValue, anchor: .center)
            }
            .accessibilityIdentifier("database-list")
        }
    }

    private func databaseRow(_ database: ExplorerDatabase) -> some View {
        Button {
            highlightedDatabaseID = database.id
            commitHighlightedDatabase()
        } label: {
            HStack {
                Label(database.name, systemImage: "cylinder")
                Spacer()
                if database == viewModel.selectedDatabase {
                    Image(systemName: "checkmark")
                        .foregroundStyle(.tint)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        // Rows are click targets only. Keyboard focus stays in the search
        // field, so rows never take focus.
        .focusEffectDisabled()
        .focusable(false)
        .background(
            highlightedDatabaseID == database.id
                ? Theme.selectionSoft
                : Color.clear,
            in: RoundedRectangle(cornerRadius: Theme.Radius.field)
        )
        .accessibilityIdentifier("database-\(database.id)")
    }

    private func commitHighlightedDatabase() {
        guard
            let database = DatabaseChooserKeyboardNavigation.database(
                withID: highlightedDatabaseID,
                in: chooserDatabases
            )
        else {
            isPresented = false
            return
        }
        commit(database)
    }

    private func commit(_ database: ExplorerDatabase) {
        viewModel.select(database: database)
        isPresented = false
    }

    private var loadedDatabases: [ExplorerDatabase] {
        guard case let .loaded(databases) = viewModel.databasesState else { return [] }
        return databases
    }

    private var chooserDatabases: [ExplorerDatabase] {
        DatabaseChooserKeyboardNavigation.orderedDatabases(
            recent: viewModel.recentDatabases,
            catalog: loadedDatabases
        )
    }

    private var keyboardDatabaseIDs: [String] { chooserDatabases.map(\.id) }

    private func moveHighlight(_ direction: DatabaseChooserMoveDirection) {
        guard let nextID = DatabaseChooserKeyboardNavigation.movedSelection(
            currentID: highlightedDatabaseID,
            in: chooserDatabases,
            direction: direction
        ) else { return }
        highlightedDatabaseID = nextID
    }

    private var selectedProfile: ExplorerProfile? {
        viewModel.profiles.first { $0.id == viewModel.selectedProfileID }
    }
}

private enum ConnectionSidebarFocus: Hashable {
    case list
}

@MainActor
private struct ProfileEditorView: View {
    @ObservedObject var viewModel: ExplorerViewModel

    /// The whole editor is one explicit two-column grid: a fixed label
    /// column and flexible controls. A fixed width keeps every row aligned
    /// regardless of which engine's fields are showing — the variable
    /// auto-sized label column of a `Form` let the longest label ("Cloudflare
    /// account ID") push its neighbors out through the sheet's left edge.
    private static let labelWidth: CGFloat = 144

    var body: some View {
        VStack(alignment: .leading, spacing: Theme.Space.l) {
            Text(viewModel.profileDraft.id == nil ? "New Connection" : "Edit Connection")
                .font(.title2.bold())
            VStack(alignment: .leading, spacing: Theme.Space.m) {
                engineCards
                nameRow
                if viewModel.profileDraft.engine == .mySQL {
                    mySQLFields
                } else {
                    d1Fields
                }
                folderRow
            }
            actionMessage
            Spacer(minLength: Theme.Space.m)
            HStack {
                Button("Cancel") { viewModel.isProfileEditorPresented = false }
                Spacer()
                Button("Test Connection") { Task { await viewModel.testProfile() } }
                Button("Save") { Task { await viewModel.saveProfile() } }
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding(Theme.Space.xl)
        .frame(width: 480)
    }

    /// Two card buttons so both engines are visible choices, matching the
    /// engine pickers of conventional SQL clients.
    private var engineCards: some View {
        HStack(spacing: Theme.Space.m) {
            engineCard(.mySQL, icon: "cylinder.split.1x2", caption: "Self-hosted server")
            engineCard(.d1, icon: "cloud", caption: "Cloudflare serverless")
        }
    }

    private func engineCard(
        _ engine: ExplorerDatabaseEngine,
        icon: String,
        caption: String
    ) -> some View {
        let isSelected = viewModel.profileDraft.engine == engine
        return Button {
            withAnimation(Theme.Motion.quick) { viewModel.profileDraft.engine = engine }
        } label: {
            HStack(spacing: Theme.Space.m) {
                Image(systemName: icon)
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(isSelected ? Theme.accent : Color.secondary)
                VStack(alignment: .leading, spacing: Theme.Space.xxs) {
                    Text(engine.displayName)
                        .font(Theme.Typography.bodyStrong)
                        .foregroundStyle(.primary)
                    Text(caption)
                        .font(Theme.Typography.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
            }
            .padding(Theme.Space.m)
            .background(
                isSelected ? Theme.accentWash : Theme.sunkenBackground,
                in: RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous)
            )
            .overlay {
                RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous)
                    .strokeBorder(isSelected ? Theme.accent : Theme.hairline, lineWidth: isSelected ? 1.5 : 1)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(engine.displayName) engine")
        .accessibilityAddTraits(isSelected ? .isSelected : [])
        .help("Connect over \(engine.displayName)")
    }

    private var nameRow: some View {
        labeledRow("Name") {
            TextField("", text: $viewModel.profileDraft.name)
                .textFieldStyle(.roundedBorder)
        }
    }

    private var folderRow: some View {
        labeledRow("Folder (optional)") {
            HStack(spacing: Theme.Space.xs) {
                TextField("", text: $viewModel.profileDraft.folder)
                    .textFieldStyle(.roundedBorder)
                if !viewModel.existingFolderNames.isEmpty {
                    Menu {
                        ForEach(viewModel.existingFolderNames, id: \.self) { folder in
                            Button(folder) { viewModel.profileDraft.folder = folder }
                        }
                        Divider()
                        Button("No folder") { viewModel.profileDraft.folder = "" }
                    } label: {
                        Image(systemName: "folder")
                    }
                    .menuStyle(.borderlessButton)
                    .help("Choose an existing folder")
                }
            }
        }
    }

    @ViewBuilder
    private var mySQLFields: some View {
        labeledRow("Host") {
            TextField("", text: $viewModel.profileDraft.host)
                .textFieldStyle(.roundedBorder)
        }
        labeledRow("Port") {
            TextField("", text: $viewModel.profileDraft.port)
                .textFieldStyle(.roundedBorder)
                .frame(maxWidth: 100)
        }
        labeledRow("TLS") {
            Picker("", selection: $viewModel.profileDraft.tlsMode) {
                ForEach(ExplorerTLSMode.allCases) { mode in Text(mode.displayName).tag(mode) }
            }
            .labelsHidden()
        }
        labeledRow("Username (optional)") {
            TextField("", text: $viewModel.profileDraft.username)
                .textFieldStyle(.roundedBorder)
        }
        labeledRow("Password") {
            SecureField(
                viewModel.profileDraft.id == nil ? "Password (optional)" : "New password (optional)",
                text: Binding(
                    get: { viewModel.profileDraft.password },
                    set: {
                        viewModel.profileDraft.password = $0
                        viewModel.profileDraft.replaceSavedPassword = true
                    }
                )
            )
            .textFieldStyle(.roundedBorder)
        }
        if viewModel.profileDraft.id != nil {
            HStack(spacing: Theme.Space.s) {
                Color.clear
                    .frame(width: Self.labelWidth)
                Button("Clear saved password") {
                    viewModel.profileDraft.password = ""
                    viewModel.profileDraft.replaceSavedPassword = true
                }
                .buttonStyle(.link)
                Spacer(minLength: 0)
                if !viewModel.profileDraft.replaceSavedPassword {
                    Text("Leave blank to keep the saved password.")
                        .font(Theme.Typography.caption)
                        .foregroundStyle(.secondary)
                }
            }
        }
        labeledRow("Access") {
            Picker("", selection: $viewModel.profileDraft.accessMode) {
                ForEach(ExplorerAccessMode.allCases) { mode in Text(mode.displayName).tag(mode) }
            }
            .labelsHidden()
        }
        labeledRow("Database (optional)") {
            TextField("", text: $viewModel.profileDraft.defaultDatabase)
                .textFieldStyle(.roundedBorder)
        }
    }

    /// D1 authenticates through the local `wrangler` login, so the form asks
    /// only for the database name, an optional account ID, and the access
    /// mode. Writes still confirm before running: read-write D1 rows are
    /// edited through `wrangler d1 execute` with the SQL shown first.
    @ViewBuilder
    private var d1Fields: some View {
        labeledRow("D1 database") {
            TextField("", text: $viewModel.profileDraft.defaultDatabase)
                .textFieldStyle(.roundedBorder)
        }
        labeledRow("Account ID (optional)") {
            TextField("", text: $viewModel.profileDraft.d1AccountID)
                .textFieldStyle(.roundedBorder)
        }
        labeledRow("Access") {
            Picker("", selection: $viewModel.profileDraft.accessMode) {
                ForEach(ExplorerAccessMode.allCases) { mode in Text(mode.displayName).tag(mode) }
            }
            .labelsHidden()
        }
        HStack(alignment: .top, spacing: Theme.Space.m) {
            Color.clear
                .frame(width: Self.labelWidth)
            Text("Uses your local wrangler login; no password is stored. Read-write mode edits cells and rows with SQL shown for confirmation first.")
                .font(Theme.Typography.caption)
                .foregroundStyle(.secondary)
        }
    }

    private func labeledRow(_ label: String, @ViewBuilder control: () -> some View) -> some View {
        HStack(alignment: .center, spacing: Theme.Space.m) {
            Text(label)
                .font(Theme.Typography.body)
                .foregroundStyle(.secondary)
                .frame(width: Self.labelWidth, alignment: .trailing)
            control()
        }
    }

    @ViewBuilder
    private var actionMessage: some View {
        switch viewModel.profileActionState {
        case .idle, .needsConfirmation:
            EmptyView()
        case .working:
            HStack { ProgressView(); Text("Working…") }
        case let .succeeded(message):
            Label(message, systemImage: "checkmark.circle.fill").foregroundStyle(.green)
        case let .failed(message):
            Label(message, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.red)
        }
    }
}

private struct ReloadFeedbackView: View {
    let interval: AutoRefreshInterval
    let isInFlight: Bool
    let autoRefresh: TableAutoRefresh
    let cycleStartedAt: Date?
    let onStop: () -> Void

    var body: some View {
        // The 0.5s timeline only advances the determinate ring; the words
        // stay put so the pill never rotates text at the user. Reasons resolve
        // inside against the timeline's now so the background pause flips
        // exactly when the 5-minute grace elapses.
        TimelineView(.periodic(from: .now, by: 0.5)) { context in
            let presentation = AutoReloadPillPresentation.resolve(
                interval: interval,
                isInFlight: isInFlight,
                pauseReasons: autoRefresh.pauseReasons(now: context.date),
                now: context.date,
                cycleStartedAt: cycleStartedAt
            )

            HStack(spacing: 6) {
                switch presentation.state {
                case .reloading:
                    ProgressView()
                        .controlSize(.small)
                        .accessibilityHidden(true)
                    Text("Reloading…")
                        .foregroundStyle(Theme.accent)
                case let .paused(reason):
                    Image(systemName: "pause.circle")
                        .foregroundStyle(Theme.Status.warning)
                        .accessibilityHidden(true)
                    Text("Paused · \(reason)")
                        .foregroundStyle(.secondary)
                        .help("Auto-reload resumes by itself once this clears. Press × to turn it off.")
                case let .scheduled(progress):
                    RingProgressView(progress: progress)
                        .frame(width: 10, height: 10)
                        .accessibilityHidden(true)
                    Text(presentation.intervalLabel)
                        .foregroundStyle(.secondary)
                }
                Button(action: onStop) {
                    Image(systemName: "xmark")
                        .font(.caption2.weight(.semibold))
                        .frame(width: 18, height: 18)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .help("Stop auto-reload")
                .accessibilityIdentifier("stop-auto-refresh")
            }
            .accessibilityElement(children: .combine)
            .accessibilityValue(presentation.accessibilityValue)
        }
        .font(.caption)
        .accessibilityIdentifier("auto-refresh-status")
    }
}

/// Fixed 10pt determinate ring for the auto-reload pill. A circular
/// `ProgressView` carries a large intrinsic size and overflows a small frame;
/// two trimmed circles stay exactly in bounds at any size.
private struct RingProgressView: View {
    let progress: Double

    var body: some View {
        ZStack {
            Circle()
                .stroke(Color.secondary.opacity(0.25), lineWidth: 1.5)
            Circle()
                .trim(from: 0, to: min(1, max(0, progress)))
                .stroke(Theme.accent, style: StrokeStyle(lineWidth: 1.5, lineCap: .round))
                .rotationEffect(.degrees(-90))
        }
    }
}

private struct RefreshProgressStrip: View {    var body: some View {
        ProgressView()
            .progressViewStyle(.linear)
            .tint(Theme.accent)
            .frame(maxWidth: .infinity)
            .padding(.horizontal, 16)
            .accessibilityIdentifier("table-refresh-progress")
    }
}

private struct RetryRow: View {
    let message: String
    let retry: () -> Void

    var body: some View {
        HStack {
            Image(systemName: "exclamationmark.triangle").foregroundStyle(.red)
            Text(message).lineLimit(2)
            Spacer()
            Button("Retry", action: retry)
        }
    }
}
