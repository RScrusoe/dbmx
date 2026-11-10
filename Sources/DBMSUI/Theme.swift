import AppKit
import SwiftUI

/// Shared visual language: signal accent, elevation surfaces, hairlines,
/// motion, radii, spacing, type scale, and small reusable interaction
/// components. Static values only — nothing here does per-frame work.
///
/// The rule that keeps the app coherent: the accent is a *signal*, not a
/// decoration. It marks where you are and nothing else. Everything that is
/// merely present stays neutral.
enum Theme {
    enum Motion {
        static let quick: Animation = .easeOut(duration: 0.14)
        static let standard: Animation = .easeOut(duration: 0.18)
        static let emphasized: Animation = .spring(response: 0.28, dampingFraction: 0.86)
        static let standardDuration: CFTimeInterval = 0.18
    }

    enum Radius {
        static let sheet: CGFloat = 16
        static let card: CGFloat = 12
        static let control: CGFloat = 7
        static let field: CGFloat = 6
        static let chip: CGFloat = 4
    }

    /// 4pt base scale. Layout uses these instead of arbitrary literals so
    /// rhythm stays consistent across panes written at different times.
    enum Space {
        static let xxs: CGFloat = 2
        static let xs: CGFloat = 4
        static let s: CGFloat = 8
        static let m: CGFloat = 12
        static let l: CGFloat = 16
        static let xl: CGFloat = 24
        static let xxl: CGFloat = 32
    }

    /// Type roles. Names describe the job, not the size, so a later scale
    /// change stays a one-line edit.
    enum Typography {
        static let title = Font.system(size: 15, weight: .semibold)
        static let sectionHeader = Font.system(size: 11, weight: .semibold)
        static let body = Font.system(size: 13, weight: .regular)
        static let bodyStrong = Font.system(size: 13, weight: .medium)
        static let secondary = Font.system(size: 12, weight: .regular)
        static let caption = Font.system(size: 11, weight: .regular)
        static let captionStrong = Font.system(size: 11, weight: .semibold)
        static let mono = Font.system(size: 12, weight: .regular, design: .monospaced)
        static let monoSmall = Font.system(size: 11, weight: .regular, design: .monospaced)
    }

    private static func adaptive(light: NSColor, dark: NSColor) -> Color {
        Color(nsColor: nsAdaptive(light: light, dark: dark))
    }

    static func nsAdaptive(light: NSColor, dark: NSColor) -> NSColor {
        NSColor(name: nil) { appearance in
            let isDark = appearance.bestMatch(from: [.darkAqua, .vibrantDark]) != nil
            return isDark ? dark : light
        }
    }

    // MARK: - Signal accent

    /// UserDefaults key for the user-selected accent, stored as a hex string
    /// such as "#0A7082". Empty or missing means the built-in teal. Stored
    /// via AppStorage/UserDefaults so no new FFI call is needed.
    static let accentHexDefaultsKey = "mydbms.accentColorHex"

    /// Canonical hex for the built-in light-mode teal, used as the settings
    /// starting point and for tests. The running default remains the adaptive
    /// teal pair below when no custom value is stored.
    static let defaultAccentHex = "#0A7082"

    /// The app's own accent. Deliberately not the macOS default blue: a
    /// teal signal reads as instrumentation, stays legible on the near-black
    /// data surfaces, and never collides with the semantic red/green/amber
    /// used to mean something specific in the grid.
    ///
    /// Reads the user-selected hex when set and parseable; otherwise falls
    /// back to the built-in adaptive teal.
    ///
    /// The default is a cached instance (not a fresh provider per access) so
    /// `Theme.Syntax.key` and similar aliases stay pointer-equal across
    /// accesses, which existing highlighter tests assert.
    static var accentNS: NSColor {
        accentMemo.color(forStoredHex: UserDefaults.standard.string(forKey: accentHexDefaultsKey))
    }

    /// Draw paths read `accentNS` per cell/frame. Parsing the stored hex each
    /// time allocated a scanner and a fresh color; the last resolved pair is
    /// reused until the stored string changes.
    private final class AccentMemo: @unchecked Sendable {
        private let lock = NSLock()
        private var storedHex: String?
        private var resolved: NSColor?

        func color(forStoredHex stored: String?) -> NSColor {
            lock.lock()
            defer { lock.unlock() }
            if let resolved, storedHex == stored { return resolved }
            let color = Theme.resolvedAccentNS(storedHex: stored)
            storedHex = stored
            resolved = color
            return color
        }
    }

    private static let accentMemo = AccentMemo()
    static var accent: Color { Color(nsColor: accentNS) }

    /// Cached built-in adaptive teal pair. Single instances preserve the
    /// previous `static let` identity semantics when no custom accent is set.
    private static let defaultAccentNSValue: NSColor = nsAdaptive(
        light: NSColor(srgbRed: 0.04, green: 0.44, blue: 0.51, alpha: 1),
        dark: NSColor(srgbRed: 0.29, green: 0.79, blue: 0.86, alpha: 1)
    )
    private static let defaultAccentSolidNSValue: NSColor = nsAdaptive(
        light: NSColor(srgbRed: 0.04, green: 0.42, blue: 0.49, alpha: 1),
        dark: NSColor(srgbRed: 0.06, green: 0.42, blue: 0.50, alpha: 1)
    )

    /// Fill behind a solid selection and behind prominent controls. Kept dark
    /// enough that white label text clears WCAG AA (>= 4.5:1) in both
    /// appearances; the previous dark-mode teal measured 4.48:1.
    ///
    /// A custom accent is darkened until white text clears 4.5:1; the
    /// built-in adaptive pair is returned unchanged when no custom value is
    /// stored.
    static var accentSolidNS: NSColor {
        if let hex = UserDefaults.standard.string(forKey: accentHexDefaultsKey)?.trimmingCharacters(in: .whitespacesAndNewlines),
           !hex.isEmpty,
           let custom = accentNSColor(fromHex: hex)
        {
            return solidAccentNSColor(forAccent: custom)
        }
        return defaultAccentSolidNSValue
    }
    static var accentSolid: Color { Color(nsColor: accentSolidNS) }

    /// Resolve the signal accent for an explicit stored hex value. Pure and
    /// testable: `nil`, empty, or unparseable input returns the built-in
    /// adaptive teal.
    static func resolvedAccentNS(storedHex: String?) -> NSColor {
        if let hex = storedHex?.trimmingCharacters(in: .whitespacesAndNewlines),
           !hex.isEmpty,
           let custom = accentNSColor(fromHex: hex)
        {
            return custom
        }
        return defaultAccentNSValue
    }

    /// Resolve the solid fill for an explicit stored hex value. Pure and
    /// testable. Custom values are darkened until white clears 4.5:1.
    static func resolvedAccentSolidNS(storedHex: String?) -> NSColor {
        if let hex = storedHex?.trimmingCharacters(in: .whitespacesAndNewlines),
           !hex.isEmpty,
           let custom = accentNSColor(fromHex: hex)
        {
            return solidAccentNSColor(forAccent: custom)
        }
        return defaultAccentSolidNSValue
    }

    /// Parse "#RRGGBB" or "RRGGBB" (case-insensitive, surrounding whitespace
    /// allowed) into an sRGB color. Returns nil for anything else, including
    /// short forms, alpha variants, and non-hex characters.
    static func accentNSColor(fromHex hex: String) -> NSColor? {
        var cleaned = hex.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        if cleaned.hasPrefix("#") { cleaned.removeFirst() }
        guard cleaned.count == 6 else { return nil }
        var value: UInt64 = 0
        let scanner = Scanner(string: cleaned)
        guard scanner.scanHexInt64(&value), scanner.isAtEnd else { return nil }
        let red = CGFloat((value & 0xFF0000) >> 16) / 255
        let green = CGFloat((value & 0x00FF00) >> 8) / 255
        let blue = CGFloat(value & 0x0000FF) / 255
        return NSColor(srgbRed: red, green: green, blue: blue, alpha: 1)
    }

    /// Format an accent color as canonical "#RRGGBB" uppercase. Returns nil
    /// when the color cannot be represented in sRGB.
    static func hexString(forAccent color: NSColor) -> String? {
        guard let rgb = color.usingColorSpace(.sRGB) else { return nil }
        var red: CGFloat = 0
        var green: CGFloat = 0
        var blue: CGFloat = 0
        var alpha: CGFloat = 0
        rgb.getRed(&red, green: &green, blue: &blue, alpha: &alpha)
        let r = max(0, min(255, Int((red * 255).rounded())))
        let g = max(0, min(255, Int((green * 255).rounded())))
        let b = max(0, min(255, Int((blue * 255).rounded())))
        return String(format: "#%02X%02X%02X", r, g, b)
    }

    /// WCAG 2.x relative luminance for an sRGB color.
    static func relativeLuminance(of color: NSColor) -> Double? {
        guard let rgb = color.usingColorSpace(.sRGB) else { return nil }
        var red: CGFloat = 0
        var green: CGFloat = 0
        var blue: CGFloat = 0
        var alpha: CGFloat = 0
        rgb.getRed(&red, green: &green, blue: &blue, alpha: &alpha)
        func linearize(_ component: Double) -> Double {
            component <= 0.04045 ? component / 12.92 : pow((component + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * linearize(Double(red)) + 0.7152 * linearize(Double(green)) + 0.0722 * linearize(Double(blue))
    }

    /// WCAG contrast ratio between two colors. Returns nil when either color
    /// cannot be represented in sRGB.
    static func contrastRatio(between first: NSColor, and second: NSColor) -> Double? {
        guard
            let firstLuminance = relativeLuminance(of: first),
            let secondLuminance = relativeLuminance(of: second)
        else { return nil }
        let lighter = max(firstLuminance, secondLuminance)
        let darker = min(firstLuminance, secondLuminance)
        return (lighter + 0.05) / (darker + 0.05)
    }

    /// Derive the solid fill behind white label text from a user-chosen
    /// accent. Repeatedly darkens toward black until white clears 4.5:1, so
    /// even very light inputs such as yellow produce a compliant fill. Pure
    /// and testable.
    static func solidAccentNSColor(forAccent accent: NSColor) -> NSColor {
        guard let rgb = accent.usingColorSpace(.sRGB) else { return accent }
        var red: CGFloat = 0
        var green: CGFloat = 0
        var blue: CGFloat = 0
        var alpha: CGFloat = 0
        rgb.getRed(&red, green: &green, blue: &blue, alpha: &alpha)
        var candidate = NSColor(srgbRed: red, green: green, blue: blue, alpha: 1)
        let white = NSColor.white
        for _ in 0..<100 {
            guard let ratio = contrastRatio(between: candidate, and: white) else { break }
            if ratio >= 4.5 { break }
            red *= 0.9
            green *= 0.9
            blue *= 0.9
            candidate = NSColor(srgbRed: red, green: green, blue: blue, alpha: 1)
        }
        return candidate
    }

    /// Text/icon color that sits on `accentSolid`.
    static let onAccent = Color.white

    // MARK: - Surfaces

    /// Deepest plane: window chrome and the navigation sidebar.
    static let sidebarBackground = adaptive(
        light: NSColor(calibratedWhite: 0.93, alpha: 1),
        dark: NSColor(calibratedWhite: 0.075, alpha: 1)
    )

    /// The working plane where data lives. Steps up from the sidebar so the
    /// two panes read as different depths rather than one flat field.
    static let contentBackground = adaptive(
        light: NSColor(calibratedWhite: 0.99, alpha: 1),
        dark: NSColor(calibratedWhite: 0.125, alpha: 1)
    )

    /// Raised plane: cards, inspectors, inline panels.
    static let raisedBackground = adaptive(
        light: NSColor(calibratedWhite: 1.0, alpha: 1),
        dark: NSColor(calibratedWhite: 0.165, alpha: 1)
    )

    /// Floating plane: palette, popovers, detached panels.
    static let overlayBackground = adaptive(
        light: NSColor(calibratedWhite: 1.0, alpha: 1),
        dark: NSColor(calibratedWhite: 0.20, alpha: 1)
    )

    /// Recessed plane: input wells and code fields.
    static let sunkenBackground = adaptive(
        light: NSColor(calibratedWhite: 0.955, alpha: 1),
        dark: NSColor(calibratedWhite: 0.09, alpha: 1)
    )

    static let scrimBackground = Color.black.opacity(0.34)

    /// AppKit counterparts for the views that draw with NSColor directly.
    static let sunkenNS = nsAdaptive(
        light: NSColor(calibratedWhite: 0.955, alpha: 1),
        dark: NSColor(calibratedWhite: 0.09, alpha: 1)
    )

    /// Text on the recessed plane (`sunkenNS`), i.e. input wells and code
    /// fields. Provided as a Theme pair rather than `labelColor` so the
    /// editor can resolve the surface and its glyphs from one appearance and
    /// never deliver a mixed light/dark pairing inside a modal.
    static let onSunkenNS = nsAdaptive(
        light: NSColor(calibratedWhite: 0.10, alpha: 1),
        dark: NSColor(calibratedWhite: 0.92, alpha: 1)
    )

    static let hairlineNS = nsAdaptive(
        light: NSColor.black.withAlphaComponent(0.13),
        dark: NSColor.white.withAlphaComponent(0.10)
    )

    // MARK: - Lines

    static let hairline = adaptive(
        light: NSColor.black.withAlphaComponent(0.13),
        dark: NSColor.white.withAlphaComponent(0.10)
    )

    /// Stronger rule for separating major regions.
    static let divider = adaptive(
        light: NSColor.black.withAlphaComponent(0.20),
        dark: NSColor.white.withAlphaComponent(0.16)
    )

    static let cardStroke = adaptive(
        light: NSColor.black.withAlphaComponent(0.10),
        dark: NSColor.white.withAlphaComponent(0.09)
    )

    // MARK: - Selection, one definition per tier

    /// Tier 1 — committed selection. The thing you are looking at.
    static var selectionSolid: Color { accentSolid }
    static let selectionSolidText = onAccent

    /// Tier 2 — keyboard preview / pending focus. Clearly visible, clearly
    /// not yet committed.
    static var selectionSoft: Color {
        adaptive(
            light: accentNS.withAlphaComponent(0.20),
            dark: accentNS.withAlphaComponent(0.26)
        )
    }

    /// Tier 3 — pointer hover. Neutral: hover is not a signal.
    static let hoverFill = adaptive(
        light: NSColor.black.withAlphaComponent(0.06),
        dark: NSColor.white.withAlphaComponent(0.075)
    )

    /// Quiet accent wash for badges and "this is active" chips.
    static var accentWash: Color {
        adaptive(
            light: accentNS.withAlphaComponent(0.13),
            dark: accentNS.withAlphaComponent(0.18)
        )
    }

    /// Neutral chip/well fill for inline code, counts, and key caps.
    static let neutralWash = adaptive(
        light: NSColor.black.withAlphaComponent(0.07),
        dark: NSColor.white.withAlphaComponent(0.09)
    )

    // MARK: - Semantic tints

    /// Reserved meanings. Nothing decorative may use these.
    enum Status {
        static let positive = Color(nsColor: nsAdaptive(
            light: NSColor(srgbRed: 0.11, green: 0.51, blue: 0.29, alpha: 1),
            dark: NSColor(srgbRed: 0.38, green: 0.82, blue: 0.55, alpha: 1)
        ))
        static let warning = Color(nsColor: nsAdaptive(
            light: NSColor(srgbRed: 0.62, green: 0.40, blue: 0.03, alpha: 1),
            dark: NSColor(srgbRed: 0.96, green: 0.72, blue: 0.31, alpha: 1)
        ))
        static let danger = Color(nsColor: nsAdaptive(
            light: NSColor(srgbRed: 0.70, green: 0.16, blue: 0.16, alpha: 1),
            dark: NSColor(srgbRed: 0.98, green: 0.47, blue: 0.45, alpha: 1)
        ))
        static var info: Color { accent }
    }

    /// Syntax colors for SQL and JSON. Tuned as one family around the teal
    /// accent rather than picked from the stock `system*` set, which reads as
    /// a 1990s IDE and clashes with the grid's semantic red/green/amber.
    enum Syntax {
        static let keyword = nsAdaptive(
            light: NSColor(srgbRed: 0.51, green: 0.20, blue: 0.62, alpha: 1),
            dark: NSColor(srgbRed: 0.78, green: 0.60, blue: 0.98, alpha: 1)
        )
        static let function = nsAdaptive(
            light: NSColor(srgbRed: 0.11, green: 0.40, blue: 0.66, alpha: 1),
            dark: NSColor(srgbRed: 0.49, green: 0.76, blue: 0.99, alpha: 1)
        )
        static let string = nsAdaptive(
            light: NSColor(srgbRed: 0.13, green: 0.47, blue: 0.35, alpha: 1),
            dark: NSColor(srgbRed: 0.51, green: 0.84, blue: 0.68, alpha: 1)
        )
        static let number = nsAdaptive(
            light: NSColor(srgbRed: 0.63, green: 0.36, blue: 0.06, alpha: 1),
            dark: NSColor(srgbRed: 0.96, green: 0.75, blue: 0.44, alpha: 1)
        )
        static let comment = nsAdaptive(
            light: NSColor.black.withAlphaComponent(0.40),
            dark: NSColor.white.withAlphaComponent(0.38)
        )
        static var key: NSColor { accentNS }
        static let literal = nsAdaptive(
            light: NSColor(srgbRed: 0.58, green: 0.24, blue: 0.44, alpha: 1),
            dark: NSColor(srgbRed: 0.93, green: 0.62, blue: 0.79, alpha: 1)
        )
    }

    /// Shadows for the two floating planes. Anything not floating gets none.
    enum Shadow {
        static let panel = (color: Color.black.opacity(0.22), radius: 14.0, y: 4.0)
        static let overlay = (color: Color.black.opacity(0.34), radius: 28.0, y: 10.0)
    }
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
                .foregroundStyle(showsConfirmation ? Theme.Status.positive : Color.secondary)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(accessibilityLabel)
        .help(accessibilityLabel)
    }
}

/// Small uppercase-free section heading used above grouped lists. Sentence
/// case with a weight step reads as structure without shouting.
struct SectionHeading: View {
    let text: String
    var trailingDetail: String?

    var body: some View {
        HStack(spacing: Theme.Space.s) {
            Text(text)
                .font(Theme.Typography.sectionHeader)
                .foregroundStyle(.secondary)
            if let trailingDetail {
                Text(trailingDetail)
                    .font(Theme.Typography.caption)
                    .foregroundStyle(.tertiary)
            }
            Spacer(minLength: 0)
        }
    }
}

/// The app's one selection treatment, so every list row in every pane picks
/// the same visual language for the same state.
enum RowSelectionState {
    case none
    case preview
    case selected
}

private struct SelectableRowModifier: ViewModifier {
    let state: RowSelectionState
    let cornerRadius: CGFloat
    @State private var isHovered = false

    private var fill: Color {
        switch state {
        case .selected: Theme.selectionSolid
        case .preview: Theme.selectionSoft
        case .none: isHovered ? Theme.hoverFill : .clear
        }
    }

    func body(content: Content) -> some View {
        content
            .foregroundStyle(state == .selected ? AnyShapeStyle(Theme.selectionSolidText) : AnyShapeStyle(.primary))
            .background(fill, in: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            .overlay(alignment: .leading) {
                // Structural marker: a rail states "active" even where the
                // fill is subtle or the row is scrolled against a busy edge.
                Capsule()
                    .fill(state == .selected ? Theme.selectionSolidText : Theme.accent)
                    .frame(width: 2.5)
                    .padding(.vertical, 3)
                    .opacity(state == .none ? 0 : 1)
            }
            .onHover { hovering in
                guard hovering != isHovered else { return }
                isHovered = hovering
            }
    }
}

extension View {
    /// The single selection treatment for list-style rows.
    func selectableRow(_ state: RowSelectionState, cornerRadius: CGFloat = Theme.Radius.field) -> some View {
        modifier(SelectableRowModifier(state: state, cornerRadius: cornerRadius))
    }

    /// Subtle hover fill behind list-style rows. `isActive` keeps an external
    /// selection visually anchored even while the pointer is elsewhere.
    func hoverHighlight(cornerRadius: CGFloat = Theme.Radius.control, isActive: Bool = false) -> some View {
        modifier(HoverHighlightModifier(cornerRadius: cornerRadius, isActive: isActive))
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
                in: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
            )
            .onHover { hovering in
                guard hovering != isHovered else { return }
                isHovered = hovering
            }
    }
}

public extension View {
    /// Applies the app's signal accent to every system control, so native
    /// buttons, pickers, focus rings, and toggles match the custom chrome
    /// instead of falling back to the macOS default blue.
    func mydbmsAppearance() -> some View {
        tint(Theme.accent)
    }
}

/// Search well used wherever the app filters a catalog. The stock rounded
/// bezel is the single strongest "generic old software" tell in the sidebar;
/// this reads as a recessed field with the search affordance built in.
///
/// Style only: the caller keeps ownership of the `TextField`, its focus
/// state, and its key handling, so existing keyboard navigation is untouched.
struct SearchFieldChrome<Content: View>: View {
    let isFocused: Bool
    var onClear: (() -> Void)?
    @ViewBuilder let content: Content

    var body: some View {
        HStack(spacing: Theme.Space.xs + 2) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(isFocused ? Theme.accent : Color.secondary)

            content
                .textFieldStyle(.plain)
                .font(Theme.Typography.body)

            if let onClear {
                Button(action: onClear) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 11))
                        .foregroundStyle(.tertiary)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Clear search")
            }
        }
        .padding(.horizontal, Theme.Space.s)
        .padding(.vertical, 5)
        .background(Theme.sunkenBackground, in: RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous)
                .stroke(isFocused ? Theme.accent : Theme.hairline, lineWidth: isFocused ? 1.5 : 1)
        }
        .animation(Theme.Motion.quick, value: isFocused)
    }
}
