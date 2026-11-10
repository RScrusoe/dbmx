@testable import DBMSUI
import AppKit
import XCTest

/// Draws the editor through AppKit instead of only inspecting attributes.
/// Missing glyph colors do not fail until something paints: AppKit falls back
/// to black, which is invisible on the dark well. Only the dark appearance
/// discriminates that case — on the light well the intended glyph color is
/// near-black too.
@MainActor
final class CellEditorRenderTests: XCTestCase {
    func testDarkModeGlyphsAreBrighterThanTheWellWhenDrawn() throws {
        _ = NSApplication.shared
        let appearance = try XCTUnwrap(NSAppearance(named: .darkAqua))
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 640, height: 320),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        window.appearance = appearance
        let textView = NSTextView(frame: NSRect(x: 0, y: 0, width: 640, height: 320))
        window.contentView = textView

        let scheme = CellEditorColorScheme.resolved(for: appearance)
        scheme.install(in: textView)
        textView.drawsBackground = true
        textView.font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
        textView.textContainerInset = NSSize(width: 8, height: 8)

        let text = #"{"name":"Ada","count":3}"#
        textView.string = text
        let storage = try XCTUnwrap(textView.textStorage)
        CellEditorStyling.apply(
            to: storage,
            text: text,
            isJSONMode: true,
            matchRanges: [],
            scheme: scheme,
            font: try XCTUnwrap(textView.font)
        )

        try XCTUnwrap(textView.layoutManager).ensureLayout(for: try XCTUnwrap(textView.textContainer))
        let rep = try XCTUnwrap(textView.bitmapImageRepForCachingDisplay(in: textView.bounds))
        textView.cacheDisplay(in: textView.bounds, to: rep)

        var brightest = 0.0
        for x in 0..<rep.pixelsWide {
            for y in 0..<rep.pixelsHigh {
                guard let color = rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { continue }
                brightest = max(brightest, Double(color.redComponent))
            }
        }
        XCTAssertGreaterThan(
            brightest,
            0.6,
            "nothing brighter than the dark well was drawn, so glyphs lost their color"
        )
    }
}
