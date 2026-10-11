import AppKit
import DBMSFFI
import SwiftUI

/// Floating evidence panel listing captured cells. Purely an overlay on top
/// of the workspace: presenting it never changes browse state.
@MainActor
struct ScratchpadPanelView: View {
    @ObservedObject var viewModel: ExplorerViewModel
    /// Held by the shell so the Escape router can tell that a confirmation
    /// dialog owns the key and must not dismiss the panel behind it.
    @Binding var isClearAllConfirmationPresented: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Label("Scratchpad", systemImage: "clipboard")
                    .font(.headline)
                Text("\(viewModel.scratchpad.count)")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
                Spacer()
                Button {
                    viewModel.toggleScratchpad()
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .help("Close scratchpad")
                .accessibilityIdentifier("scratchpad-close")
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 10)

            Divider()

            if viewModel.scratchpad.isEmpty {
                VStack(spacing: 8) {
                    Spacer()
                    ContentUnavailableView(
                        "No captured cells",
                        systemImage: "clipboard",
                        description: Text("Right-click a cell and choose \"Add to scratchpad\".")
                    )
                    Spacer()
                }
            } else {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 4) {
                        ForEach(viewModel.scratchpad.entries) { entry in
                            entryRow(entry)
                        }
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 6)
                }
            }

            Divider()
            HStack {
                Button("Copy Selected Value") {
                    copySelectedEntry()
                }
                .disabled(selectedEntryID == nil || selectedEntry == nil)
                Spacer()
                Button("Clear All", role: .destructive) {
                    isClearAllConfirmationPresented = true
                }
                .disabled(viewModel.scratchpad.isEmpty)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
        }
        .frame(width: 340)
        .background(.bar)
        .clipShape(RoundedRectangle(cornerRadius: 12))
        .overlay {
            RoundedRectangle(cornerRadius: 12)
                .strokeBorder(Theme.cardStroke)
        }
        .shadow(color: Theme.Shadow.panel.color, radius: Theme.Shadow.panel.radius, y: Theme.Shadow.panel.y)
        .confirmationDialog(
            "Remove all \(viewModel.scratchpad.count) entries?",
            isPresented: $isClearAllConfirmationPresented,
            titleVisibility: .visible
        ) {
            Button("Clear All", role: .destructive) { viewModel.clearScratchpad() }
            Button("Cancel", role: .cancel) {}
        }
        .accessibilityIdentifier("scratchpad-panel")
    }

    @State private var selectedEntryID: UUID?

    private var selectedEntry: ScratchpadEntry? {
        viewModel.scratchpad.entries.first(where: { $0.id == selectedEntryID })
    }

    private func entryRow(_ entry: ScratchpadEntry) -> some View {
        ScratchpadEntryRow(
            entry: entry,
            isSelected: selectedEntryID == entry.id,
            onRemove: { viewModel.removeScratchpadEntry(id: entry.id) },
            onSelect: {
                selectedEntryID = entry.id
                viewModel.navigateToScratchpadEntry(entry)
            }
        )
    }

    private func copySelectedEntry() {
        guard let entry = selectedEntry else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(entry.copyValue, forType: .string)
    }
}

@MainActor
private struct ScratchpadEntryRow: View {
    let entry: ScratchpadEntry
    let isSelected: Bool
    let onRemove: () -> Void
    let onSelect: () -> Void

    @State private var isHovered = false

    var body: some View {
        HStack(alignment: .top, spacing: 6) {
            VStack(alignment: .leading, spacing: 2) {
                Text("\(entry.tableName).\(entry.columnName)")
                    .font(.caption.weight(.semibold))
                    .lineLimit(1)
                    .truncationMode(.middle)
                Text(entry.isNullValue ? "—" : entry.value)
                    .font(.caption.monospaced())
                    .lineLimit(2)
                    .truncationMode(.tail)
                    .foregroundStyle(entry.isNullValue ? .secondary : .primary)
                    .textSelection(.enabled)
                Text(entry.capturedAt.formatted(date: .omitted, time: .shortened))
                    .font(.caption2)
                    .foregroundStyle(.tertiary)
            }
            Spacer(minLength: 4)
            VStack(spacing: 4) {
                CopyButton(accessibilityLabel: "Copy raw value") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(entry.copyValue, forType: .string)
                }
                Button(role: .destructive) {
                    onRemove()
                } label: {
                    Image(systemName: "trash")
                }
                .buttonStyle(.borderless)
                .help("Remove entry")
            }
            .opacity(isHovered ? 1 : 0.55)
        }
        .padding(6)
        .background(isSelected ? Theme.selectionSoft : Color.clear, in: RoundedRectangle(cornerRadius: Theme.Radius.field, style: .continuous))
        .hoverHighlight(cornerRadius: Theme.Radius.field)
        .contentShape(Rectangle())
        .onHover { hovering in
            guard hovering != isHovered else { return }
            withAnimation(Theme.Motion.quick) { isHovered = hovering }
        }
        .onTapGesture(perform: onSelect)
        .accessibilityIdentifier("scratchpad-entry-\(entry.id.uuidString)")
    }
}
