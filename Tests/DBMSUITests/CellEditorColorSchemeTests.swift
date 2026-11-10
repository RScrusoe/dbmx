@testable import DBMSUI
import AppKit
import XCTest

/// The cell editor resolves its surface and glyphs as one paired color scheme.
/// These tests pin the invariants that failed in the wild: the pair always
/// comes from a single appearance and stays legible on the recessed Theme well
/// in both light and dark modes.
@MainActor
final class CellEditorColorSchemeTests: XCTestCase {
    private static let lightAppearance = NSAppearance(named: .aqua)!
    private static let darkAppearance = NSAppearance(named: .darkAqua)!

    private static let contrastFloor = 4.5

    func testLightSchemeContrastMeetsAccessibilityFloor() {
        let scheme = CellEditorColorScheme.resolved(for: Self.lightAppearance)
        let ratio = Theme.contrastRatio(between: scheme.foreground, and: scheme.background)
        guard let ratio else { return XCTFail("scheme colors must resolve in sRGB") }
        XCTAssertGreaterThanOrEqual(ratio, Self.contrastFloor)
    }

    func testDarkSchemeContrastMeetsAccessibilityFloor() {
        let scheme = CellEditorColorScheme.resolved(for: Self.darkAppearance)
        let ratio = Theme.contrastRatio(between: scheme.foreground, and: scheme.background)
        guard let ratio else { return XCTFail("scheme colors must resolve in sRGB") }
        XCTAssertGreaterThanOrEqual(ratio, Self.contrastFloor)
    }

    /// The whole failure mode was a mixed pairing: one color resolved in a
    /// different appearance than the other. Resolved schemes must differ
    /// across modes, because if both modes produced identical colors at least
    /// one mode is not genuinely themed.
    func testSchemesDifferBetweenAppearances() {
        let light = CellEditorColorScheme.resolved(for: Self.lightAppearance)
        let dark = CellEditorColorScheme.resolved(for: Self.darkAppearance)
        XCTAssertNotEqual(light, dark)
    }

    /// The caret borrows the glyph color. A caret tinted independently is how
    /// an invisible insertion point sneaks back in.
    func testInsertionPointMatchesForeground() {
        for appearance in [Self.lightAppearance, Self.darkAppearance] {
            let scheme = CellEditorColorScheme.resolved(for: appearance)
            assertEquivalentColor(scheme.insertionPoint, scheme.foreground, name: "insertion point")
        }
    }

    /// The editor well is the recessed plane, not the modal card's raised
    /// surface: the field must read as an input well against near-black
    /// (dark) and white (light) cards alike.
    func testBackgroundComesFromTheRecessedPlane() {
        for appearance in [Self.lightAppearance, Self.darkAppearance] {
            let scheme = CellEditorColorScheme.resolved(for: appearance)
            let sunken = Self.concrete(Theme.sunkenNS, in: appearance)
            assertEquivalentColor(scheme.background, sunken, name: "editor background")
        }
    }

    /// JSON tokens sit on the same well as the glyphs. Every token color must
    /// stay legible there in both modes; a palette resolved against the other
    /// appearance is exactly how colored text would vanish into the well.
    func testEveryTokenColorClearsTheContrastFloorOnTheEditorWell() {
        for appearance in [Self.lightAppearance, Self.darkAppearance] {
            let scheme = CellEditorColorScheme.resolved(for: appearance)
            let palette = scheme.palette
            let colors: [(String, NSColor)] = [
                ("object key", palette.objectKey),
                ("string", palette.stringValue),
                ("number", palette.number),
                ("literal", palette.literal),
            ]
            for (name, color) in colors {
                guard let ratio = Theme.contrastRatio(between: color, and: scheme.background) else {
                    XCTFail("\(name) must resolve in sRGB")
                    continue
                }
                XCTAssertGreaterThanOrEqual(ratio, Self.contrastFloor, "\(name) contrast \(ratio)")
            }
        }
    }

    func testTokenPaletteDiffersBetweenAppearances() {
        let light = CellEditorColorScheme.resolved(for: Self.lightAppearance).palette
        let dark = CellEditorColorScheme.resolved(for: Self.darkAppearance).palette
        XCTAssertNotEqual(light, dark)
    }

    /// Installs all three surfaces the editor draws with. Dropping one would
    /// strand the old system-color pairing behind in a make/update split.
    func testInstallCoversTextViewSurfaces() {
        let textView = NSTextView()
        let scheme = CellEditorColorScheme.resolved(for: Self.darkAppearance)
        scheme.install(in: textView)
        assertEquivalentColor(textView.backgroundColor, scheme.background, name: "text-view background")
        assertEquivalentColor(textView.textColor, scheme.foreground, name: "text-view text")
        assertEquivalentColor(textView.insertionPointColor, scheme.insertionPoint, name: "text-view caret")
    }

    /// Same sampling mechanism as the scheme resolver, independently spelled
    /// so a resolver bug cannot cancel out the assertion.
    private static func concrete(_ color: NSColor, in appearance: NSAppearance) -> NSColor {
        var sampled: NSColor = color
        appearance.performAsCurrentDrawingAppearance {
            sampled = color.usingColorSpace(.sRGB) ?? color
        }
        return sampled
    }

    private func assertEquivalentColor(
        _ first: NSColor?,
        _ second: NSColor?,
        name: String,
        file: StaticString = #filePath,
        line: UInt = #line
    ) {
        guard
            let firstComponents = first?.rgbaComponents(file: file, line: line),
            let secondComponents = second?.rgbaComponents(file: file, line: line)
        else { return }
        XCTAssertEqual(firstComponents.red, secondComponents.red, accuracy: 0.002, file: file, line: line)
        XCTAssertEqual(firstComponents.green, secondComponents.green, accuracy: 0.002, file: file, line: line)
        XCTAssertEqual(firstComponents.blue, secondComponents.blue, accuracy: 0.002, file: file, line: line)
        XCTAssertEqual(firstComponents.alpha, secondComponents.alpha, accuracy: 0.002, file: file, line: line)
    }
}

private extension Optional where Wrapped == NSColor {
    func rgbaComponents(file: StaticString, line: UInt) -> (red: CGFloat, green: CGFloat, blue: CGFloat, alpha: CGFloat)? {
        flatMap { $0.rgbaComponents(file: file, line: line) }
    }
}

private extension NSColor {
    func rgbaComponents(file: StaticString, line: UInt) -> (red: CGFloat, green: CGFloat, blue: CGFloat, alpha: CGFloat)? {
        guard let sRGB = usingColorSpace(.sRGB) else {
            XCTFail("\(self) must resolve in sRGB", file: file, line: line)
            return nil
        }
        var red: CGFloat = 0
        var green: CGFloat = 0
        var blue: CGFloat = 0
        var alpha: CGFloat = 0
        sRGB.getRed(&red, green: &green, blue: &blue, alpha: &alpha)
        return (red, green, blue, alpha)
    }
}
