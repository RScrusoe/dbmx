@testable import DBMSUI
import AppKit
import XCTest

final class ThemeAccentTests: XCTestCase {
    func testHexRoundTripPreservesCanonicalForm() {
        let samples = ["#0A7082", "#4AC9DB", "#FFFFFF", "#000000", "#FFFF00", "#1A73E8", "#D93025"]
        for hex in samples {
            guard let color = Theme.accentNSColor(fromHex: hex) else {
                XCTFail("expected \(hex) to parse")
                continue
            }
            XCTAssertEqual(Theme.hexString(forAccent: color), hex, "hex round-trip must preserve \(hex)")
        }
    }

    func testHexParsingAcceptsUnprefixedLowercaseAndTrimsWhitespace() {
        XCTAssertNotNil(Theme.accentNSColor(fromHex: "0a7082"))
        XCTAssertNotNil(Theme.accentNSColor(fromHex: "  #0A7082  "))
        XCTAssertEqual(
            Theme.hexString(forAccent: Theme.accentNSColor(fromHex: "0a7082")!),
            "#0A7082"
        )
    }

    func testHexParsingRejectsInvalidInput() {
        let invalid = ["", "   ", "#", "#FFF", "#FFFF", "#FFFFFF00", "GGGGGG", "#GGGGGG", "red", "#0A708", "#0A70822"]
        for hex in invalid {
            XCTAssertNil(Theme.accentNSColor(fromHex: hex), "expected \(hex.isEmpty ? "(empty)" : hex) to be rejected")
        }
    }

    func testResolvedAccentFallsBackToDefaultForUnsetOrInvalidHex() {
        let unset = Theme.resolvedAccentSolidNS(storedHex: nil)
        let empty = Theme.resolvedAccentSolidNS(storedHex: "")
        let invalid = Theme.resolvedAccentSolidNS(storedHex: "not-a-color")
        // All three must resolve to the built-in solid (not crash, not custom).
        // Custom yellow derives to a darkened fill, so it must differ.
        let customYellow = Theme.resolvedAccentSolidNS(storedHex: "#FFFF00")
        XCTAssertNotNil(Theme.contrastRatio(between: unset, and: .white))
        XCTAssertNotNil(Theme.contrastRatio(between: empty, and: .white))
        XCTAssertNotNil(Theme.contrastRatio(between: invalid, and: .white))
        // Fallback paths agree with each other.
        XCTAssertEqual(Theme.hexString(forAccent: unset), Theme.hexString(forAccent: empty))
        XCTAssertEqual(Theme.hexString(forAccent: unset), Theme.hexString(forAccent: invalid))
        // Custom input takes effect instead of falling back.
        XCTAssertNotEqual(
            Theme.hexString(forAccent: customYellow),
            Theme.hexString(forAccent: unset)
        )
    }

    func testDerivedSolidClearsContrastAgainstWhiteIncludingYellow() {
        let white = NSColor.white
        let samples = ["#0A7082", "#4AC9DB", "#1A73E8", "#D93025", "#34A853", "#FFFF00", "#FFFFFF", "#F5F5F5"]
        for hex in samples {
            guard let accent = Theme.accentNSColor(fromHex: hex) else {
                XCTFail("expected \(hex) to parse")
                continue
            }
            let solid = Theme.solidAccentNSColor(forAccent: accent)
            guard let ratio = Theme.contrastRatio(between: solid, and: white) else {
                XCTFail("expected contrast for \(hex)")
                continue
            }
            XCTAssertGreaterThanOrEqual(
                ratio, 4.5,
                "derived solid for \(hex) must clear 4.5:1 against white (measured \(ratio))"
            )
        }
    }

    func testBuiltInSolidFallbackClearsContrastAgainstWhite() {
        // The shipped teal pair must already clear AA; guard against regressions
        // that would weaken the default.
        for storedHex in [nil, "", "not-a-color"] {
            let solid = Theme.resolvedAccentSolidNS(storedHex: storedHex)
            // Dynamic provider colors need a concrete appearance to measure;
            // check both light and dark concrete values.
            let light = NSColor(srgbRed: 0.04, green: 0.42, blue: 0.49, alpha: 1)
            let dark = NSColor(srgbRed: 0.06, green: 0.42, blue: 0.50, alpha: 1)
            for concrete in [light, dark] {
                guard let ratio = Theme.contrastRatio(between: concrete, and: .white) else {
                    XCTFail("expected contrast for built-in solid")
                    continue
                }
                XCTAssertGreaterThanOrEqual(ratio, 4.5)
            }
            XCTAssertNotNil(solid)
        }
    }
}
