import AppKit
import SwiftUI

/// Shared visual language: adaptive surfaces, hairlines, motion, radii, and
/// small reusable interaction components. Static values only — nothing here
/// does per-frame work.
enum Theme {
    enum Motion {
        static let quick: Animation = .easeOut(duration: 0.14)
        static let standard: Animation = .easeOut(duration: 0.18)
        static let emphasized: Animation = .spring(response: 0.28, dampingFraction: 0.86)
        static let standardDuration: CFTimeInterval = 0.18
    }

    enum Radius {
        static let card: CGFloat = 12
        static let control: CGFloat = 7
        static let field: CGFloat = 6
    }

    private static func adaptive(light: NSColor, dark: NSColor) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            let isDark = appearance.bestMatch(from: [.darkAqua, .vibrantDark]) != nil
            return isDark ? dark : light
        })
    }

    static let sidebarBackground = adaptive(
        light: .windowBackgroundColor,
        dark: NSColor(calibratedWhite: 0.055, alpha: 1)
    )

    static let contentBackground = adaptive(
        light: NSColor(calibratedWhite: 0.98, alpha: 1),
        dark: NSColor(calibratedWhite: 0.11, alpha: 1)
    )

    static let hairline = adaptive(
        light: NSColor.black.withAlphaComponent(0.16),
        dark: NSColor.white.withAlphaComponent(0.12)
    )

    static let hoverFill = Color.primary.opacity(0.06)

    static let selectionFill = Color.accentColor.opacity(0.14)

    static let cardStroke = Color.primary.opacity(0.09)
}

/// Button that acknowledges a completed copy with a brief checkmark swap.
struct CopyButton: View {
    let accessibilityLabel: String
    let action: () -> Void

    @State private var showsConfirmation = false

    init(accessibilityLabel: String = "Copy", action: @escaping () -> Void) {
        self.accessibilityLabel = accessibilityLabel
        self.action = action
    }

    var body: some View {
        Button {
            action()
            withAnimation(Theme.Motion.quick) { showsConfirmation = true }
            Task { @MainActor in
                try? await Task.sleep(nanoseconds: 900_000_000)
                guard !Task.isCancelled else { return }
                withAnimation(Theme.Motion.quick) { showsConfirmation = false }
            }
        } label: {
            Image(systemName: showsConfirmation ? "checkmark" : "doc.on.doc")
                .foregroundStyle(showsConfirmation ? Color.green : Color.secondary)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(accessibilityLabel)
        .help(accessibilityLabel)
    }
}

private struct HoverHighlightModifier: ViewModifier {
    let cornerRadius: CGFloat
    let isActive: Bool
    @State private var isHovered = false

    func body(content: Content) -> some View {
        content
            .background(
                (isActive || isHovered) ? Theme.hoverFill : .clear,
                in: RoundedRectangle(cornerRadius: cornerRadius)
            )
            .onHover { hovering in
                guard hovering != isHovered else { return }
                isHovered = hovering
            }
    }
}

extension View {
    /// Subtle hover fill behind list-style rows. `isActive` keeps an external
    /// selection visually anchored even while the pointer is elsewhere.
    func hoverHighlight(cornerRadius: CGFloat = Theme.Radius.control, isActive: Bool = false) -> some View {
        modifier(HoverHighlightModifier(cornerRadius: cornerRadius, isActive: isActive))
    }
}
