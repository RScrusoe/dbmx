import AppKit
import DBMSFFI
import SwiftUI
import UniformTypeIdentifiers

/// Compact status control shared by the workspace and Diagnostics window. It
/// uses both a symbol and text so the state is never communicated by color
/// alone.
public struct DiagnosticsCaptureIndicator: View {
    public let state: DiagnosticsCaptureState
    public let action: () -> Void

    public init(state: DiagnosticsCaptureState, action: @escaping () -> Void) {
        self.state = state
        self.action = action
    }

    private var tint: Color {
        switch state {
        case .off: .secondary
        case .capturing: .orange
        case .paused: .yellow
        }
    }

    public var body: some View {
        Button(action: action) {
            Label {
                Text(state.displayName)
            } icon: {
                Image(systemName: state == .off ? "waveform.path.ecg" : "record.circle.fill")
            }
            .font(.caption.weight(.medium))
            .foregroundStyle(tint)
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(tint.opacity(0.12), in: Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Diagnostics (\(state.displayName))")
        .accessibilityHint("Open the Diagnostics window")
        .help("Open Diagnostics")
    }
}

/// A separate, non-modal diagnostics workspace. It stays useful as a
/// lightweight "Stats for Nerds" panel even when the user is not looking at
/// raw statements: summary cards surface latency, cache, pool, volume, and
/// error health before the timeline.
@MainActor
public struct DiagnosticsWindowView: View {
    @ObservedObject private var store: DiagnosticsStore
    @State private var showsCaptureWarning = false
    @State private var showsRevealWarning = false
    @State private var showsRawSQLWarning = false
    @State private var showsClearConfirmation = false
    @State private var pendingRawSQL: String?
    @State private var isOpeningLogs = false
    @State private var logError: String?

    public init(store: DiagnosticsStore) {
        _store = ObservedObject(wrappedValue: store)
    }

    public var body: some View {
        VStack(spacing: 0) {
            header
            summaryStrip
            Divider()
            NavigationSplitView {
                timeline
            } detail: {
                detail
            }
            .navigationSplitViewColumnWidth(min: 330, ideal: 440, max: 600)
        }
        .frame(minWidth: 980, minHeight: 640)
        .background(Theme.contentBackground)
        .onAppear { store.windowDidAppear() }
        .onDisappear { store.windowDidDisappear() }
        .task(id: store.captureState) { await store.pollWhileVisible() }
        .alert("Capture can include sensitive SQL", isPresented: $showsCaptureWarning) {
            Button("Start Capture") { store.enableCapture() }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Statements and bound parameter values remain in bounded memory only and are cleared with the session trace. Endpoints, credentials, and result rows are never captured.")
        }
        .alert("Reveal parameter values?", isPresented: $showsRevealWarning) {
            Button("Reveal for This Session") { store.revealSensitiveValuesAfterConfirmation() }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Parameter values may contain personal data, tokens, or credentials. They are not exported automatically and will be hidden again when capture is turned off or the trace is cleared.")
        }
        .alert("Copy raw SQL?", isPresented: $showsRawSQLWarning) {
            Button("Copy Raw SQL") {
                if let pendingRawSQL,
                   let rawSQL = DiagnosticsSQLCopyPolicy.rawSQL(pendingRawSQL, confirmed: true) {
                    copyToPasteboard(rawSQL)
                }
                pendingRawSQL = nil
            }
            Button("Cancel", role: .cancel) { pendingRawSQL = nil }
        } message: {
            Text("This copies the exact captured statement text. SQL may contain sensitive literals or identifiers. Continue only if it is safe to place this text on the clipboard.")
        }
        .confirmationDialog(
            "Clear Diagnostics Trace?",
            isPresented: $showsClearConfirmation,
            titleVisibility: .visible
        ) {
            Button("Clear Trace", role: .destructive) { store.clear() }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("The in-memory timeline and its counters will be removed. Capture state is unchanged.")
        }
        .alert("Unable to Open App Logs", isPresented: Binding(
            get: { logError != nil },
            set: { if !$0 { logError = nil } }
        )) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(logError ?? "Try again.")
        }
    }

    private var header: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Diagnostics")
                    .font(.title2.weight(.semibold))
                Text("Session-only query and performance trace · app logs use macOS Unified Logging")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Spacer(minLength: 12)

            DiagnosticsCaptureIndicator(state: store.captureState) {
                if store.captureState == .off {
                    showsCaptureWarning = true
                } else {
                    store.disableCapture()
                }
            }

            logsMenu

            if store.captureState != .off {
                Button {
                    store.togglePause()
                } label: {
                    Label(
                        store.captureState == .paused ? "Resume" : "Pause",
                        systemImage: store.captureState == .paused ? "play.fill" : "pause.fill"
                    )
                }
                .keyboardShortcut("p", modifiers: [.command, .shift])
                .accessibilityHint("Pause or resume recording database operations")
            }

            Menu {
                Button("Clear Trace", role: .destructive) { showsClearConfirmation = true }
                    .keyboardShortcut("k", modifiers: [.command, .shift])
                Divider()
                Button(store.revealsSensitiveValues ? "Hide Parameter Values" : "Reveal Parameter Values") {
                    if store.revealsSensitiveValues {
                        store.hideSensitiveValues()
                    } else {
                        showsRevealWarning = true
                    }
                }
                .disabled(!store.events.contains(where: \.hasSensitiveParameters))
            } label: {
                Image(systemName: "ellipsis.circle")
                    .font(.title3)
            }
            .menuStyle(.borderlessButton)
            .accessibilityLabel("Diagnostics actions")
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 14)
    }

    private var logsMenu: some View {
        Menu {
            Button("Open in Default App") {
                createAndOpenLogs()
            }
            Button("Choose Application…") {
                chooseApplicationAndOpenLogs()
            }
            Divider()
            Button("Reveal Log Folder in Finder") {
                revealLogFolder()
            }
        } label: {
            Label(isOpeningLogs ? "Preparing Logs…" : "Open Logs…", systemImage: "doc.text.magnifyingglass")
        }
        .disabled(isOpeningLogs)
        .accessibilityIdentifier("open-application-logs")
        .help("Create a recent app log snapshot and open it in the default or chosen app")
    }

    private func chooseApplicationAndOpenLogs() {
        let panel = NSOpenPanel()
        panel.title = "Choose an App for MyDBMS Logs"
        panel.message = "Choose Cursor, Zed, TextEdit, or another text editor."
        panel.allowedContentTypes = [.applicationBundle]
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false
        guard panel.runModal() == .OK, let applicationURL = panel.url else { return }
        createAndOpenLogs(with: applicationURL)
    }

    private func createAndOpenLogs(with applicationURL: URL? = nil) {
        guard !isOpeningLogs else { return }
        isOpeningLogs = true
        logError = nil
        Task { @MainActor in
            defer { isOpeningLogs = false }
            do {
                let logURL = try await ApplicationLogSnapshot.create()
                if let applicationURL {
                    _ = try await NSWorkspace.shared.open(
                        [logURL],
                        withApplicationAt: applicationURL,
                        configuration: NSWorkspace.OpenConfiguration()
                    )
                } else {
                    guard NSWorkspace.shared.open(logURL) else {
                        throw ApplicationLogSnapshotError.unableToOpen
                    }
                }
            } catch {
                logError = error.localizedDescription
            }
        }
    }

    private func revealLogFolder() {
        do {
            try FileManager.default.createDirectory(
                at: ApplicationLogSnapshot.logDirectory,
                withIntermediateDirectories: true,
                attributes: [.posixPermissions: 0o700]
            )
            NSWorkspace.shared.selectFile(
                nil,
                inFileViewerRootedAtPath: ApplicationLogSnapshot.logDirectory.path
            )
        } catch {
            logError = error.localizedDescription
        }
    }

    private var summaryStrip: some View {
        let summary = store.summary
        let totalBytes = summary.totalBytesAvailable ? DiagnosticsFormatting.bytes(summary.totalBytes) : "—"
        let cacheBytes = summary.cacheBytesAvailable ? DiagnosticsFormatting.bytes(summary.cacheBytes) : "bytes unavailable"
        return ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                DiagnosticsMetricCard(
                    title: "Retained events",
                    value: summary.retainedEventCount.formatted(),
                    detail: "\(summary.statementCount.formatted()) lifetime SQL statements",
                    systemImage: "list.number"
                )
                DiagnosticsMetricCard(
                    title: "Total latency p50 / p95",
                    value: "\(DiagnosticsFormatting.duration(summary.p50Nanoseconds)) / \(DiagnosticsFormatting.duration(summary.p95Nanoseconds))",
                    detail: "max \(DiagnosticsFormatting.duration(summary.maxNanoseconds))",
                    systemImage: "speedometer"
                )
                DiagnosticsMetricCard(
                    title: "Rows / columns",
                    value: "\(summary.totalRows.formatted()) / \(summary.columnsReturned.formatted())",
                    detail: "\(totalBytes) total bytes",
                    systemImage: "arrow.down.doc"
                )
                DiagnosticsMetricCard(
                    title: "Outcomes",
                    value: "\(summary.successCount.formatted()) successes",
                    detail: "\(summary.failureCount.formatted()) failed · \(summary.timeoutCount.formatted()) timed out · \(summary.cancellationCount.formatted()) cancelled",
                    systemImage: "checkmark.circle"
                )
                DiagnosticsMetricCard(
                    title: "Operation mix",
                    value: summary.operationCounts.isEmpty ? "—" : "\(summary.operationCounts.count) kinds",
                    detail: operationMixDetail(summary.operationCounts),
                    systemImage: "chart.bar.xaxis"
                )
                DiagnosticsMetricCard(
                    title: "Cache",
                    value: "\(summary.cacheHits) hits · \(summary.cacheMisses) misses",
                    detail: "\(cacheBytes) · \(summary.cacheEvictions) evictions",
                    systemImage: "archivebox"
                )
                DiagnosticsMetricCard(
                    title: "Explorer pool",
                    value: summary.poolTelemetryAvailable ? "\(summary.poolReuses) reused" : "—",
                    detail: summary.poolTelemetryAvailable ? "\(summary.poolAcquisitions) acquisition signals" : "reuse telemetry unavailable",
                    systemImage: "arrow.triangle.2.circlepath"
                )
                DiagnosticsMetricCard(
                    title: "Health",
                    value: "\(summary.failureCount) failures",
                    detail: "\(store.droppedCount) dropped events",
                    systemImage: summary.failureCount == 0 ? "checkmark.shield" : "exclamationmark.shield"
                )
            }
            .padding(.horizontal, 18)
            .padding(.bottom, 14)
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Diagnostics summary")
    }

    private func operationMixDetail(_ counts: [DiagnosticsOperationCount]) -> String {
        guard !counts.isEmpty else { return "operation mix unavailable" }
        let visible = counts.prefix(3).map { "\($0.operation) \($0.count.formatted())" }.joined(separator: " · ")
        let remaining = counts.count - min(counts.count, 3)
        return remaining > 0 ? "\(visible) · +\(remaining) more" : visible
    }

    private var timeline: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                TextField("Search SQL or context", text: filterTextBinding)
                    .textFieldStyle(.plain)
                    .accessibilityLabel("Search diagnostics")
                filterMenu
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
            .background(Theme.sidebarBackground)

            if let transportError = store.transportError {
                Label(transportError, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }

            if store.filteredEvents.isEmpty {
                ContentUnavailableView {
                    Label("No matching operations", systemImage: "waveform.path.ecg")
                } description: {
                    Text(store.events.isEmpty ? "Start capture, then use the database workspace." : "Try clearing a filter or search phrase.")
                }
            } else {
                List(selection: selectedEventBinding) {
                    ForEach(store.filteredEvents) { event in
                        DiagnosticsTimelineRow(event: event)
                            .tag(event.id)
                            .contentShape(Rectangle())
                            .accessibilityIdentifier("diagnostics-event-\(event.id)")
                    }
                }
                .listStyle(.sidebar)
            }
        }
        .navigationTitle("Timeline")
    }

    private var filterMenu: some View {
        Menu {
            Button {
                store.filter.operation = nil
            } label: {
                Label("All operations", systemImage: store.filter.operation == nil ? "checkmark" : "")
            }
            Divider()
            ForEach(DiagnosticsOperationKind.allCases) { kind in
                Button {
                    store.filter.operation = kind
                } label: {
                    Label(kind.displayName, systemImage: store.filter.operation == kind ? "checkmark" : kind.systemImage)
                }
            }
            Divider()
            Toggle("Failures and timeouts", isOn: failuresOnlyBinding)
            Toggle("Slow (≥ 500 ms)", isOn: slowOnlyBinding)
            Divider()
            Button("Reset filters") { store.filter = DiagnosticsFilter() }
        } label: {
            Image(systemName: "line.3.horizontal.decrease.circle")
        }
        .menuStyle(.borderlessButton)
        .accessibilityLabel("Filter diagnostics timeline")
        .help("Filter timeline")
    }

    @ViewBuilder
    private var detail: some View {
        if let selectedEvent = store.events.first(where: { $0.id == store.selectedEventID }) {
            DiagnosticsEventDetail(event: selectedEvent, revealsSensitiveValues: store.revealsSensitiveValues) {
                pendingRawSQL = selectedEvent.sql
                showsRawSQLWarning = true
            } copyParameters: {
                copyToPasteboard(selectedEvent.parameterDisplay(revealingSensitiveValues: store.revealsSensitiveValues))
            } requestReveal: {
                showsRevealWarning = true
            }
            .id(selectedEvent.id)
        } else {
            ContentUnavailableView {
                Label("Select an operation", systemImage: "sidebar.left")
        } description: {
                Text("Choose a timeline entry to inspect SQL, parameters, total duration, cache, and errors.")
            }
        }
    }

    private var filterTextBinding: Binding<String> {
        Binding(
            get: { store.filter.text },
            set: { store.filter.text = $0 }
        )
    }

    private var failuresOnlyBinding: Binding<Bool> {
        Binding(
            get: { store.filter.failuresOnly },
            set: { store.filter.failuresOnly = $0 }
        )
    }

    private var slowOnlyBinding: Binding<Bool> {
        Binding(
            get: { store.filter.slowOnly },
            set: { store.filter.slowOnly = $0 }
        )
    }

    private var selectedEventBinding: Binding<UInt64?> {
        Binding(
            get: { store.selectedEventID },
            set: { selectedID in
                store.select(store.events.first { $0.id == selectedID })
            }
        )
    }

    private func copyToPasteboard(_ value: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(value, forType: .string)
    }
}

private struct DiagnosticsMetricCard: View {
    let title: String
    let value: String
    let detail: String
    let systemImage: String

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: systemImage)
                .font(.title3)
                .foregroundStyle(Color.accentColor)
                .frame(width: 24)
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Text(value)
                    .font(.subheadline.weight(.semibold).monospacedDigit())
                    .lineLimit(1)
                Text(detail)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .frame(minWidth: 155, alignment: .leading)
        .background(.background, in: RoundedRectangle(cornerRadius: Theme.Radius.control))
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.control)
                .stroke(Theme.cardStroke, lineWidth: 1)
        }
        .accessibilityElement(children: .combine)
    }
}

private struct DiagnosticsTimelineRow: View {
    let event: DiagnosticsEvent

    private var outcomeTint: Color {
        switch event.outcome {
        case .success: .green
        case .failure, .timeout: .red
        case .cancelled: .orange
        }
    }

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: event.operation.systemImage)
                .foregroundStyle(.secondary)
                .frame(width: 19)
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(event.displayOperationName)
                        .font(.subheadline.weight(.medium))
                    Text(event.durationDisplay)
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(.secondary)
                    Spacer(minLength: 0)
                    Image(systemName: event.outcome.systemImage)
                        .foregroundStyle(outcomeTint)
                    Text(event.outcome.displayName)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                Text(event.contextTitle)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                Text(event.sql.replacingOccurrences(of: "\n", with: " "))
                    .font(.caption2.monospaced())
                    .foregroundStyle(.primary.opacity(0.72))
                    .lineLimit(1)
            }
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(event.displayOperationName), \(event.outcome.displayName), \(event.durationDisplay), \(event.contextTitle)")
    }
}

private struct DiagnosticsEventDetail: View {
    let event: DiagnosticsEvent
    let revealsSensitiveValues: Bool
    let copySQL: () -> Void
    let copyParameters: () -> Void
    let requestReveal: () -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                HStack(alignment: .firstTextBaseline) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(event.displayOperationName)
                            .font(.title3.weight(.semibold))
                        Text(event.contextTitle)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Text(event.recordedAt.formatted(date: .omitted, time: .standard))
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(.secondary)
                }

                metadataGrid
                detailSection("What this event means") {
                    Text(event.explanation)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                }
                if event.isSQLStatement {
                    detailSection("SQL statement · captured as-is") {
                        codeBlock(event.sql, copyLabel: "Copy Raw SQL…", copyAction: copySQL)
                    }
                } else {
                    detailSection("Engine signal") {
                        Text(event.sql)
                            .font(.body.monospaced())
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                detailSection("Parameters") {
                    HStack(alignment: .top, spacing: 10) {
                        Text(event.parameterDisplay(revealingSensitiveValues: revealsSensitiveValues))
                            .font(.body.monospaced())
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        if event.hasSensitiveParameters && !revealsSensitiveValues {
                            Button("Reveal…", action: requestReveal)
                                .buttonStyle(.bordered)
                                .accessibilityHint("Ask for confirmation before showing sensitive parameter values")
                        }
                        CopyButton(accessibilityLabel: "Copy parameters", action: copyParameters)
                    }
                }
                detailSection("Cache and pool") {
                    VStack(alignment: .leading, spacing: 8) {
                        detailRow("Cache", value: event.cache.displayName)
                        if let cacheBytes = event.cacheBytes {
                            detailRow("Cache bytes", value: DiagnosticsFormatting.bytes(cacheBytes))
                        }
                        detailRow("Cache evictions", value: event.cacheEvictions.formatted())
                        if let poolReused = event.poolReused {
                            detailRow("Explorer pool", value: poolReused ? "Pool acquisition reused" : "New pool acquisition")
                        }
                    }
                }
                if let errorMessage = event.errorMessage, !errorMessage.isEmpty {
                    detailSection("Error") {
                        Label(errorMessage, systemImage: event.outcome.systemImage)
                            .foregroundStyle(.red)
                            .textSelection(.enabled)
                    }
                }
            }
            .padding(22)
        }
        .background(Theme.contentBackground)
        .navigationTitle("Operation details")
    }

    private var metadataGrid: some View {
        Grid(alignment: .leading, horizontalSpacing: 24, verticalSpacing: 8) {
            GridRow {
                detailRow("Outcome", value: event.outcome.displayName)
                detailRow("Total duration", value: event.durationDisplay)
            }
            GridRow {
                detailRow("Rows", value: DiagnosticsFormatting.count(event.rowsReturned))
                detailRow("Columns", value: DiagnosticsFormatting.count(event.columnsReturned))
            }
            GridRow {
                detailRow("Bytes", value: DiagnosticsFormatting.bytes(event.bytesReturned))
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func detailSection<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title)
                .font(.headline)
            content()
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func codeBlock(_ value: String, copyLabel: String, copyAction: @escaping () -> Void) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Text(value)
                .font(.body.monospaced())
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
            CopyButton(accessibilityLabel: copyLabel, action: copyAction)
        }
        .padding(10)
        .background(.background, in: RoundedRectangle(cornerRadius: Theme.Radius.control))
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.control)
                .stroke(Theme.cardStroke, lineWidth: 1)
        }
    }

    private func detailRow(_ title: String, value: String) -> some View {
        LabeledContent(title, value: value)
            .font(.subheadline)
            .textSelection(.enabled)
    }
}
