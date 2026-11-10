@testable import DBMSUI
import AppKit
import XCTest

/// The editor applies base color, JSON tokens, and find matches in one pass.
/// These pin the failure this replaced: a find pass that removed foreground
/// colors left the whole value painting AppKit's default black on the dark
/// well until something unrelated reapplied the scheme.
@MainActor
final class CellEditorStylingTests: XCTestCase {
    private static let darkAppearance = NSAppearance(named: .darkAqua)!
    private static let lightAppearance = NSAppearance(named: .aqua)!

    private var font: NSFont {
        NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
    }

    private func styled(
        _ text: String,
        isJSONMode: Bool = true,
        query: String = "",
        appearance: NSAppearance = CellEditorStylingTests.darkAppearance
    ) -> (storage: NSTextStorage, scheme: CellEditorColorScheme) {
        let scheme = CellEditorColorScheme.resolved(for: appearance)
        let storage = NSTextStorage(string: text)
        CellEditorStyling.apply(
            to: storage,
            text: text,
            isJSONMode: isJSONMode,
            matchRanges: CellEditorSupport.findMatchNSRanges(in: text, query: query),
            scheme: scheme,
            font: font
        )
        return (storage, scheme)
    }

    private func foreground(_ storage: NSTextStorage, at location: Int) -> NSColor? {
        storage.attribute(.foregroundColor, at: location, effectiveRange: nil) as? NSColor
    }

    private func background(_ storage: NSTextStorage, at location: Int) -> NSColor? {
        storage.attribute(.backgroundColor, at: location, effectiveRange: nil) as? NSColor
    }

    func testEveryCharacterKeepsAGlyphColorInBothModes() {
        let text = #"{"name":"Ada","n":3,"ok":true}"#
        for isJSONMode in [true, false] {
            for appearance in [Self.darkAppearance, Self.lightAppearance] {
                let (storage, scheme) = styled(text, isJSONMode: isJSONMode, appearance: appearance)
                XCTAssertEqual(storage.length, (text as NSString).length)
                for location in 0..<storage.length {
                    XCTAssertNotNil(
                        foreground(storage, at: location),
                        "\(isJSONMode ? "JSON" : "text") mode left index \(location) without a color"
                    )
                }
                XCTAssertEqual(foreground(storage, at: 0), scheme.foreground)
            }
        }
    }

    func testJSONModePaintsTokenColors() {
        let text = #"{"k": 1, "flag": true, "s": "v"}"#
        let (storage, scheme) = styled(text)
        let ns = text as NSString

        XCTAssertEqual(foreground(storage, at: ns.range(of: "\"k\"").location), scheme.palette.objectKey)
        XCTAssertEqual(foreground(storage, at: ns.range(of: "1").location), scheme.palette.number)
        XCTAssertEqual(foreground(storage, at: ns.range(of: "true").location), scheme.palette.literal)
        XCTAssertEqual(foreground(storage, at: ns.range(of: "\"v\"").location), scheme.palette.stringValue)
        XCTAssertEqual(foreground(storage, at: ns.range(of: "{").location), scheme.foreground)
    }

    func testTextModeStaysPlain() {
        let text = #"{"k": 1}"#
        let (storage, scheme) = styled(text, isJSONMode: false)
        for location in 0..<storage.length {
            XCTAssertEqual(foreground(storage, at: location), scheme.foreground)
        }
    }

    func testInvalidJSONFallsBackToTheSchemeForeground() {
        let text = #"{"k": }"#
        let (storage, scheme) = styled(text)
        for location in 0..<storage.length {
            XCTAssertEqual(foreground(storage, at: location), scheme.foreground)
        }
    }

    func testFindMatchesPaintAndThenRestoreTheTokenColor() {
        let text = #"{"name":"Ada"}"#
        let ns = text as NSString
        let valueLocation = ns.range(of: "\"Ada\"").location
        let matchLocation = ns.range(of: "Ada").location

        let matched = styled(text, query: "Ada")
        XCTAssertEqual(foreground(matched.storage, at: matchLocation), CellEditorStyling.matchForeground)
        XCTAssertEqual(background(matched.storage, at: matchLocation), CellEditorStyling.matchBackground)
        XCTAssertEqual(
            foreground(matched.storage, at: valueLocation),
            matched.scheme.palette.stringValue
        )

        let cleared = styled(text, query: "")
        XCTAssertNil(background(cleared.storage, at: matchLocation))
        XCTAssertEqual(
            foreground(cleared.storage, at: matchLocation),
            cleared.scheme.palette.stringValue
        )
    }

    /// A query edit must repaint the whole value, not only the ranges that are
    /// matches in the new query: the previous match text has to leave the
    /// match style behind.
    func testChangingTheQueryRestoresThePreviousMatchText() {
        let text = #"{"a":"needle","b":"hay"}"#
        let ns = text as NSString
        let needle = ns.range(of: "needle").location
        let hay = ns.range(of: "hay").location

        let first = styled(text, query: "needle")
        XCTAssertEqual(foreground(first.storage, at: needle), CellEditorStyling.matchForeground)

        let second = styled(text, query: "hay")
        XCTAssertEqual(foreground(second.storage, at: needle), second.scheme.palette.stringValue)
        XCTAssertEqual(foreground(second.storage, at: hay), CellEditorStyling.matchForeground)
    }

    func testMatchesOutsideTheStorageAreIgnored() {
        let text = #"{"a":1}"#
        let storage = NSTextStorage(string: text)
        let scheme = CellEditorColorScheme.resolved(for: Self.darkAppearance)
        CellEditorStyling.apply(
            to: storage,
            text: text,
            isJSONMode: true,
            matchRanges: [NSRange(location: storage.length - 1, length: 5)],
            scheme: scheme,
            font: font
        )
        XCTAssertEqual(foreground(storage, at: storage.length - 1), scheme.foreground)
    }
}
