import DBMSFFI
import SwiftUI

/// Keyboard movement for the connection sidebar. Arrow keys only update the
/// pending row; the connection (and its database chooser) is activated by
/// Return. Mouse activation is kept in the view so a click remains immediate.
enum ConnectionSidebarMoveDirection {
    case up
    case down

    init?(_ direction: MoveCommandDirection) {
        switch direction {
        case .up: self = .up
        case .down: self = .down
        case .left, .right: return nil
        @unknown default: return nil
        }
    }
}

enum ConnectionSidebarKeyboardNavigation {
    /// Matches the sidebar's folder-first ordering and per-folder name sort.
    static func orderedProfiles(_ profiles: [ExplorerProfile]) -> [ExplorerProfile] {
        let grouped = Dictionary(grouping: profiles) { profile in
            let folder = profile.folder?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return folder.isEmpty ? "Connections" : folder
        }
        let folders = grouped.keys.sorted { lhs, rhs in
            if lhs == "Connections" { return true }
            if rhs == "Connections" { return false }
            return lhs.localizedStandardCompare(rhs) == .orderedAscending
        }
        return folders.flatMap { folder in
            (grouped[folder] ?? []).sorted {
                $0.name.localizedStandardCompare($1.name) == .orderedAscending
            }
        }
    }

    /// A first arrow enters the first/last connection. Movement clamps at
    /// both ends rather than wrapping around unexpectedly.
    static func movedSelection(
        currentID: String?,
        in profiles: [ExplorerProfile],
        direction: ConnectionSidebarMoveDirection
    ) -> String? {
        guard !profiles.isEmpty else { return nil }
        guard let currentIndex = profiles.firstIndex(where: { $0.id == currentID }) else {
            return direction == .down ? profiles.first?.id : profiles.last?.id
        }

        switch direction {
        case .up:
            return profiles[max(profiles.startIndex, currentIndex - 1)].id
        case .down:
            return profiles[min(profiles.index(before: profiles.endIndex), currentIndex + 1)].id
        }
    }

    static func profile(withID id: String?, in profiles: [ExplorerProfile]) -> ExplorerProfile? {
        guard let id else { return nil }
        return profiles.first { $0.id == id }
    }
}
