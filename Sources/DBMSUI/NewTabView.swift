import DBMSFFI
import SwiftUI

/// Landing page for a blank context. It keeps the connection sidebar as the
/// canonical setup path while making the user's most useful destinations one
/// double-click away.
@MainActor
struct QuickConnectLandingView: View {
    let destinations: [RecentQuickConnect]
    let profiles: [ExplorerProfile]
    let isOpening: Bool
    let failureMessage: String?
    let onOpen: (RecentQuickConnect) -> Void
    let onChooseDatabase: () -> Void
    let onAddConnection: () -> Void

    private var profileByID: [String: ExplorerProfile] {
        Dictionary(uniqueKeysWithValues: profiles.map { ($0.id, $0) })
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 30) {
                hero

                if let failureMessage {
                    failureBanner(message: failureMessage)
                }

                if destinations.isEmpty {
                    emptyState
                } else {
                    recentDestinations
                }

                footerActions
            }
            .frame(maxWidth: 960, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .center)
            .padding(.horizontal, 44)
            .padding(.vertical, 42)
        }
        .scrollIndicators(.hidden)
        .background(Theme.contentBackground)
        .accessibilityIdentifier("quick-connect-landing")
    }

    private var hero: some View {
        HStack(alignment: .top, spacing: 18) {
            ZStack {
                RoundedRectangle(cornerRadius: 16, style: .continuous)
                    .fill(Color.accentColor.opacity(0.14))
                Image(systemName: "bolt.horizontal.circle.fill")
                    .font(.system(size: 31, weight: .medium))
                    .foregroundStyle(.tint)
            }
            .frame(width: 66, height: 66)

            VStack(alignment: .leading, spacing: 7) {
                Text("QUICK CONNECT")
                    .font(.caption.weight(.semibold))
                    .tracking(1.1)
                    .foregroundStyle(.tint)
                Text("Pick up where you left off")
                    .font(.system(size: 28, weight: .bold, design: .rounded))
                Text("Jump straight back into a cluster, database, and the table you were investigating.")
                    .font(.body)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            Spacer(minLength: 0)

            if isOpening {
                ProgressView()
                    .controlSize(.small)
                    .padding(.top, 8)
                    .accessibilityLabel("Opening recent destination")
            }
        }
        .accessibilityElement(children: .combine)
    }

    private var recentDestinations: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(alignment: .firstTextBaseline) {
                Label("Recent destinations", systemImage: "clock.arrow.circlepath")
                    .font(.headline)
                Spacer()
                Text("\(destinations.count) of 10")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.tertiary)
            }

            LazyVGrid(
                columns: [GridItem(.adaptive(minimum: 255, maximum: 390), spacing: 14)],
                spacing: 14
            ) {
                ForEach(destinations) { destination in
                    if let profile = profileByID[destination.profileID] {
                        QuickConnectTile(
                            destination: destination,
                            profile: profile,
                            isDisabled: isOpening,
                            onOpen: { onOpen(destination) }
                        )
                    }
                }
            }
            .accessibilityIdentifier("quick-connect-grid")
        }
    }

    private var emptyState: some View {
        VStack(alignment: .leading, spacing: 14) {
            Image(systemName: "sparkles")
                .font(.title2)
                .foregroundStyle(.tint)
            Text("Your fast lane starts here")
                .font(.title3.weight(.semibold))
            Text("Open a table once and MyDBMS will remember its cluster, database, and last table here for next time. Filters and sort are intentionally left behind.")
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(22)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.cardStroke.opacity(0.04), in: RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous)
                .stroke(Theme.cardStroke, lineWidth: 1)
        }
        .accessibilityIdentifier("quick-connect-empty")
    }

    private func failureBanner(message: String) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(.orange)
            VStack(alignment: .leading, spacing: 3) {
                Text("Recent destination unavailable")
                    .font(.subheadline.weight(.semibold))
                Text(message)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Spacer()
        }
        .padding(13)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous))
        .accessibilityIdentifier("quick-connect-error")
    }

    private var footerActions: some View {
        HStack(spacing: 10) {
            Button {
                onChooseDatabase()
            } label: {
                Label("Browse databases", systemImage: "cylinder")
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.small)
            .disabled(profiles.isEmpty)
            .accessibilityIdentifier("quick-connect-browse-databases")

            Button {
                onAddConnection()
            } label: {
                Label("Add connection", systemImage: "plus")
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .accessibilityIdentifier("quick-connect-add-connection")

            Spacer()

            Label("Double-click a tile to open a fresh table view", systemImage: "cursorarrow.click.2")
                .font(.caption)
                .foregroundStyle(.tertiary)
        }
        .accessibilityElement(children: .contain)
    }
}

struct QuickConnectTile: View {
    let destination: RecentQuickConnect
    let profile: ExplorerProfile
    let isDisabled: Bool
    let onOpen: () -> Void

    @State private var isHovered = false

    static let interactionHint = "Double-click anywhere on this card to open a fresh table view"

    private var accessibilityID: String { "quick-connect-\(destination.id)" }
    private var helpText: String {
        "Double-click to open \(destination.databaseName).\(destination.tableName) with fresh browse controls"
    }
    private var accessTint: Color {
        profile.accessMode == .readOnly ? .orange : .blue
    }
    private var profileGroup: String {
        let folder = profile.folder?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return folder.isEmpty ? "Connection" : folder
    }
    private var tileFill: Color {
        isHovered ? Color.accentColor.opacity(0.07) : Theme.cardStroke.opacity(0.045)
    }
    private var tileStroke: Color {
        isHovered ? Color.accentColor.opacity(0.5) : Theme.cardStroke
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            connectionHeader
            destinationDetails
            Divider()
            openHint
        }
        .padding(17)
        .frame(maxWidth: .infinity, minHeight: 190, alignment: .leading)
        .background(
            isHovered ? Color.accentColor.opacity(0.07) : Theme.cardStroke.opacity(0.045),
            in: RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous)
        )
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous)
                .stroke(isHovered ? Color.accentColor.opacity(0.5) : Theme.cardStroke, lineWidth: 1)
        }
        .contentShape(RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous))
        .opacity(isDisabled ? 0.6 : 1)
        .onHover { hovering in
            withAnimation(Theme.Motion.quick) { isHovered = hovering }
        }
        .onTapGesture(count: 2) {
            guard !isDisabled else { return }
            onOpen()
        }
        .disabled(isDisabled)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isButton)
        .accessibilityLabel("\(profile.name), \(destination.databaseName), \(destination.tableName)")
        .accessibilityHint(Self.interactionHint)
        .accessibilityAction {
            guard !isDisabled else { return }
            onOpen()
        }
        .accessibilityIdentifier(accessibilityID)
        .help(helpText)
    }

    private var connectionHeader: some View {
        HStack(alignment: .top, spacing: 12) {
            ZStack {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(Color.accentColor.opacity(isHovered ? 0.2 : 0.13))
                Image(systemName: "externaldrive.connected.to.line.below")
                    .font(.system(size: 18, weight: .semibold))
                    .foregroundStyle(.tint)
            }
            .frame(width: 42, height: 42)

            VStack(alignment: .leading, spacing: 3) {
                Text(profileGroup)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
                Text(profile.name)
                    .font(.headline)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }

            Spacer(minLength: 4)
            accessBadge
        }
    }

    private var accessBadge: some View {
        Text(profile.accessMode.displayName)
            .font(.caption2.weight(.semibold))
            .foregroundStyle(accessTint)
            .padding(.horizontal, 7)
            .padding(.vertical, 4)
            .background(accessTint.opacity(0.13), in: Capsule())
    }

    private var destinationDetails: some View {
        VStack(alignment: .leading, spacing: 7) {
            Text(destination.databaseName)
                .font(.body.weight(.semibold))
                .lineLimit(1)
                .truncationMode(.middle)
                .frame(maxWidth: .infinity, alignment: .leading)
                .overlay(alignment: .leading) {
                    Image(systemName: "cylinder.fill")
                        .font(.caption)
                        .foregroundStyle(.tint)
                        .offset(x: -17)
                }
                .padding(.leading, 17)
            HStack(spacing: 6) {
                Image(systemName: "tablecells")
                Text(destination.tableName)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            .font(.subheadline.monospaced())
            .foregroundStyle(.secondary)
        }
    }

    private var openHint: some View {
        HStack(spacing: 6) {
            Image(systemName: "cursorarrow.click.2")
            Text(Self.interactionHint)
            Spacer()
        }
        .font(.caption.weight(.medium))
        .foregroundStyle(isHovered ? Color.accentColor : Color.secondary)
    }
}
