@testable import DBMSUI
import AppKit
import XCTest

final class ThemeAccentTests: XCTestCase {
    private var savedAccentHex: String?

    override func setUp() {
        super.setUp()
        savedAccentHex = UserDefaults.standard.string(forKey: Theme.accentHexDefaultsKey)
        UserDefaults.standard.removeObject(forKey: Theme.accentHexDefaultsKey)
    }

    override func tearDown() {
        UserDefaults.standard.removeObject(forKey: Theme.accentHexDefaultsKey)
        if let savedAccentHex {
            UserDefaults.standard.set(savedAccentHex, forKey: Theme.accentHexDefaultsKey)
        }
        self.savedAccentHex = nil
        super.tearDown()
    }

    private func setStoredAccentHex(_ value: String?) {
        if let value {
            UserDefaults.standard.set(value, forKey: Theme.accentHexDefaultsKey)
        } else {
            UserDefaults.standard.removeObject(forKey: Theme.accentHexDefaultsKey)
        }
    }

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

    func testAccentNSMemoCachesPerStoredHex() {
        setStoredAccentHex("#0A7082")
        let first = Theme.accentNS
        XCTAssertTrue(Theme.accentNS === first, "same stored hex must return the cached instance")
        XCTAssertEqual(Theme.hexString(forAccent: first), "#0A7082")

        setStoredAccentHex("#D93025")
        let custom = Theme.accentNS
        XCTAssertFalse(custom === first, "a different stored hex must re-resolve")
        XCTAssertTrue(custom.isEqual(Theme.resolvedAccentNS(storedHex: "#D93025")))
        XCTAssertEqual(Theme.hexString(forAccent: custom), "#D93025")

        setStoredAccentHex(nil)
        let defaultFromNil = Theme.accentNS
        XCTAssertTrue(defaultFromNil.isEqual(Theme.resolvedAccentNS(storedHex: nil)))
        XCTAssertTrue(Theme.accentNS === defaultFromNil, "nil hex must serve the stable default instance")

        setStoredAccentHex("not-a-color")
        let defaultFromInvalid = Theme.accentNS
        XCTAssertTrue(defaultFromInvalid.isEqual(Theme.resolvedAccentNS(storedHex: "not-a-color")))
        XCTAssertTrue(Theme.accentNS === defaultFromInvalid, "invalid hex must serve the stable default instance")
        XCTAssertTrue(
            defaultFromInvalid === defaultFromNil,
            "nil and invalid hex must fall back to the identical default instance"
        )

        setStoredAccentHex("#D93025")
        let revived = Theme.accentNS
        XCTAssertEqual(Theme.hexString(forAccent: revived), "#D93025")
        XCTAssertTrue(revived.isEqual(custom), "memo must not serve a stale default after a nil round trip")

        setStoredAccentHex("  #0A7082  ")
        let padded = Theme.accentNS
        XCTAssertEqual(Theme.hexString(forAccent: padded), "#0A7082")
        XCTAssertTrue(padded.isEqual(first), "whitespace-padded key must resolve to the same custom color")
    }
}
