import AppKit
import SwiftUI

/// Centered ⌘K command palette. All search runs against view-model caches;
/// this view only renders results and forwards keyboard operations.
@MainActor
struct CommandPaletteView: View {
    @ObservedObject var viewModel: ExplorerViewModel
    @State private var query = ""
    @State private var highlight = PaletteHighlight()
    @State private var keyMonitor: Any?
    @FocusState private var isFieldFocused: Bool

    private let itemHeight: CGFloat = 40

    var body: some View {
        ZStack {
            Theme.scrimBackground
                .contentShape(Rectangle())
                .onTapGesture { viewModel.dismissCommandPalette() }

            VStack(spacing: 0) {
                layerHeader
                Divider()
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass")
                        .foregroundStyle(.secondary)
                    TextField("Search…", text: $query)
                        .textFieldStyle(.plain)
                        .font(.title3)
                        .focused($isFieldFocused)
                        .accessibilityIdentifier("command-palette-field")
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)

                Divider()

                if viewModel.commandPaletteResults.items.isEmpty {
                    emptyResults
                } else {
                    resultsList
                }

                Divider()
                footer
            }
            .frame(width: 620)
            .frame(maxHeight: 480)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: Theme.Radius.card))
            .clipShape(RoundedRectangle(cornerRadius: Theme.Radius.card))
            .shadow(color: Theme.Shadow.overlay.color, radius: Theme.Shadow.overlay.radius, y: Theme.Shadow.overlay.y)
            .padding(40)
        }
        .onAppear {
            query = ""
            highlight.reset()
            isFieldFocused = true
            installKeyMonitor()
        }
        .onDisappear {
            if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
            keyMonitor = nil
        }
        .onChange(of: query) { _, newValue in
            viewModel.setCommandPaletteText(newValue)
            highlight.reset()
        }
        .onChange(of: viewModel.commandPaletteLayer) { _, _ in
            highlight.reset()
        }
        .onChange(of: viewModel.commandPaletteResults.items.count) { _, newValue in
            highlight.clamp(count: newValue)
        }
    }

    /// Arrows, Enter, Tab, and Backspace-on-empty must win over the field's
    /// default text editing, so they run through a local event monitor while
    /// the palette is open. Escape is *not* claimed here: the shell's single
    /// router owns it, and a second Escape consumer in a second monitor is
    /// what made the old ordering depend on monitor registration order.
    private func installKeyMonitor() {
        if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            guard viewModel.isCommandPalettePresented else { return event }
            switch event.keyCode {
            case WindowKeyCode.downArrow:
                moveHighlight(1)
                return nil
            case WindowKeyCode.upArrow:
                moveHighlight(-1)
                return nil
            case 36: // enter
                commitSelection(closeAfter: true)
                return nil
            case 48: // tab
                commitSelection(closeAfter: false)
                return nil
            case 51: // backspace
                if query.isEmpty, viewModel.commandPaletteBackspaceOnEmpty() {
                    highlight.reset()
                    return nil
                }
                return event
            default:
                return event
            }
        }
    }

    private var layerHeader: some View {
        HStack(spacing: 8) {
            Text(viewModel.commandPaletteLayer.label)
                .font(.caption.weight(.semibold))
                .padding(.horizontal, 7)
                .padding(.vertical, 2)
                .background(Theme.accentWash, in: Capsule())
            Text(viewModel.commandPaletteLayer.hint)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Spacer()
            if canRefreshCatalog {
                Button {
                    viewModel.refreshCommandPaletteCatalog()
                } label: {
                    if viewModel.commandPaletteCatalogIsLoading {
                        ProgressView()
                            .controlSize(.small)
                    } else {
                        Image(systemName: "arrow.clockwise")
                    }
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .help("Refresh catalog")
                .accessibilityLabel("Refresh catalog")
                .accessibilityIdentifier("command-palette-refresh-catalog")
            }
            Button {
                viewModel.dismissCommandPalette()
            } label: {
                Image(systemName: "xmark.circle.fill")
                    .foregroundStyle(.secondary)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Close palette")
        }
        .padding(.horizontal, 14)
        .padding(.top, 12)
    }

    @ViewBuilder
    private var emptyResults: some View {
        VStack(spacing: 8) {
            if viewModel.commandPaletteCatalogIsLoading {
                ProgressView("Loading catalog…")
            } else if let error = viewModel.commandPaletteCatalogFailureMessage {
                Image(systemName: "exclamationmark.triangle")
                    .font(.title2)
                    .foregroundStyle(.orange)
                Text(error)
                    .foregroundStyle(.secondary)
                Button("Retry") { viewModel.refreshCommandPaletteCatalog() }
            } else {
                Image(systemName: "magnifyingglass")
                    .font(.title2)
                    .foregroundStyle(.secondary)
                Text(emptyMessage)
                    .foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, minHeight: 120)
        .accessibilityIdentifier("command-palette-empty")
    }

    private var emptyMessage: String {
        switch viewModel.commandPaletteLayer {
        case .default:
            "No recent destinations or open tabs yet"
        case .connections:
            "No connections found"
        case .recentTables:
            "No recent tables yet — open a table and it will appear here"
        case .browseDatabases:
            "No databases match"
        case let .browseTables(database):
            "No tables match \(database.name)"
        case .databases:
            "No databases match"
        case let .tables(database):
            "No tables match \(database.name)"
        case .actions:
            "No matching action"
        }
    }

    private var canRefreshCatalog: Bool {
        switch viewModel.commandPaletteLayer {
        case .browseDatabases, .databases, .browseTables, .tables: true
        default: false
        }
    }

    private var resultsList: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(Array(viewModel.commandPaletteResults.items.enumerated()), id: \.element.id) { index, item in
                        paletteRow(item: item, index: index)
                            .id(item.id)
                    }
                    if viewModel.commandPaletteResults.isTruncated {
                        Label("Refine your search to see more", systemImage: "line.3.horizontal.decrease")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                    }
                }
                .padding(.bottom, 4)
            }
            .frame(minHeight: 80)
            .onChange(of: highlight.index) { _, _ in
                // Keyboard moves scroll the new row into view; hover never
                // does, so wheel scrolling is never fought by a snap-back.
                guard highlight.shouldScroll,
                      let item = viewModel.commandPaletteResults.items[safe: highlight.index]
                else { return }
                highlight.consumeScrollRequest()
                proxy.scrollTo(item.id, anchor: .center)
            }
        }
    }

    private func paletteRow(item: CommandPaletteItem, index: Int) -> some View {
        HStack(spacing: 10) {
            Image(systemName: iconName(for: item))
                .foregroundStyle(.secondary)
                .frame(width: 18)
            VStack(alignment: .leading, spacing: 1) {
                Text(item.title)
                    .lineLimit(1)
                if let subtitle = item.subtitle {
                    Text(subtitle)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
            Spacer()
            if highlight.index == index {
                Text("↩")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.horizontal, 14)
        .frame(height: itemHeight)
        .contentShape(Rectangle())
        .background(highlight.index == index ? Theme.selectionSoft : Color.clear)
        .onHover { hovering in
            if hovering { highlight.hover(index: index, count: viewModel.commandPaletteResults.items.count) }
        }
        .onTapGesture {
            // A click commits the row under the pointer, even if the pointer
            // entered and clicked before SwiftUI delivered its hover update.
            highlight.hover(index: index, count: viewModel.commandPaletteResults.items.count)
            commitSelection(item, closeAfter: true)
        }
    }

    private var footer: some View {
        HStack(spacing: 14) {
            keyHint("↑↓", "Navigate")
            keyHint("↩", "Select")
            keyHint("⇥", "Keep open")
            keyHint("esc", "Close")
            Spacer()
            Text("\(viewModel.commandPaletteResults.items.count) result\(viewModel.commandPaletteResults.items.count == 1 ? "" : "s")")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
    }

    private func keyHint(_ key: String, _ meaning: String) -> some View {
        HStack(spacing: 3) {
            Text(key)
                .padding(.horizontal, 4)
                .background(Theme.neutralWash, in: RoundedRectangle(cornerRadius: Theme.Radius.chip, style: .continuous))
            Text(meaning)
        }
    }

    private func iconName(for item: CommandPaletteItem) -> String {
        switch item.destination {
        case .table: "tablecells"
        case .database: "cylinder"
        case .connection: "externaldrive.connected.to.line.below"
        case .loadDatabaseCatalog, .loadTableCatalog: "arrow.down.circle"
        case .tab: "rectangle.on.rectangle"
        case .recentDestination: "clock.arrow.circlepath"
        case .action: "bolt.horizontal"
        }
    }

    private func commitSelection(closeAfter: Bool) {
        guard let item = viewModel.commandPaletteResults.items[safe: highlight.index] else { return }
        commitSelection(item, closeAfter: closeAfter)
    }

    private func commitSelection(_ item: CommandPaletteItem, closeAfter: Bool) {
        if closeAfter {
            viewModel.selectCommandPaletteItem(item)
            query = ""
        } else {
            viewModel.acceptCommandPaletteItemWithoutClosing(item)
            // Chaining (e.g. db: pick → table pick) resets the field while
            // the palette stays open on the new layer.
            query = ""
        }
    }

    private func moveHighlight(_ delta: Int) {
        highlight.move(delta: delta, count: viewModel.commandPaletteResults.items.count)
    }
}
