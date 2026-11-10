import XCTest
@testable import DBMSUI

/// The cell value inspector selects its whole value on open and mirrors that
/// onto the clipboard, so a paste needs no keystroke. These tests pin what
/// lands there, because every failure mode is silent: a truncated value or a
/// rewritten datetime looks like a successful copy of something else.
final class CellEditorAutoCopyTests: XCTestCase {

    // MARK: - Payload rule

    func testJSONObjectIsCopiedPrettyPrinted() {
        let compact = #"{"name":"Ada","active":true,"id":7}"#
        let payload = CellEditorSupport.editorPayload(for: compact)

        // Compared as a sorted set of comma-stripped lines: `JSONSerialization`
        // rebuilds an object through a dictionary, so neither member order nor
        // which member is written last is part of the contract. Formatting is.
        let lines = payload.split(separator: "\n")
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .map { $0.hasSuffix(",") ? String($0.dropLast()) : $0 }
        XCTAssertEqual(lines.sorted(), [
            "{",
            "\"active\" : true",
            "\"id\" : 7",
            "\"name\" : \"Ada\"",
            "}",
        ].sorted())
    }

    func testJSONArrayIsCopiedPrettyPrinted() {
        let payload = CellEditorSupport.editorPayload(for: #"[1,{"a":"b"}]"#)

        XCTAssertTrue(payload.contains("\n"), "An array must be formatted, not copied as one line.")
        XCTAssertEqual(
            payload,
            """
            [
              1,
              {
                "a" : "b"
              }
            ]
            """
        )
    }

    func testURLsInsideJSONAreNotEscaped() {
        // A database client's most common JSON payload is full of URLs. If the
        // copied text were `https:\/\/...` the user would paste escape noise
        // into another tool.
        XCTAssertEqual(
            CellEditorSupport.editorPayload(for: #"{"url":"https://example.com/a"}"#),
            """
            {
              "url" : "https://example.com/a"
            }
            """
        )
    }

    func testDatetimeCopiesItsRawDatabaseText() {
        // The editor also previews datetime cells as interpreted local time.
        // The clipboard must not follow that preview: the raw value is what the
        // user needs to paste into a query or another client.
        let raw = "2026-10-01 15:13:57"

        XCTAssertEqual(CellEditorSupport.editorPayload(for: raw), raw)
    }

    func testTimestampFractionalSecondsAndTimezoneSurviveByteForByte() {
        for raw in [
            "2026-10-01T15:13:57.123456Z",
            "2026-10-01 15:13:57+05:30",
            "0000-00-00 00:00:00",
            "12:34:56",
        ] {
            XCTAssertEqual(CellEditorSupport.editorPayload(for: raw), raw)
        }
    }

    func testScalarAndInvalidValuesAreCopiedUnchanged() {
        // A scalar is valid JSON but has nothing to format, and text that only
        // looks structured must reach the clipboard exactly as stored.
        for raw in [
            "42",
            "true",
            "null",
            #""just a quoted string""#,
            "{not json}",
            "line one\nline two",
            "  padded  ",
        ] {
            XCTAssertEqual(CellEditorSupport.editorPayload(for: raw), raw)
        }
    }

    func testPayloadIsIdempotentSoReformattingNeverRewritesBytes() {
        // The editor re-selects all when the complete value replaces the
        // preview, and again on a JSON/Text mode switch. If formatting were not
        // idempotent the clipboard could hold different bytes than the editor
        // shows.
        let compact = #"{"a":[1,2],"b":{"c":"d"}}"#
        let once = CellEditorSupport.editorPayload(for: compact)

        XCTAssertEqual(CellEditorSupport.editorPayload(for: once), once)
    }

    // MARK: - Open-time decision

    func testOpeningCopiesTheDisplayedValue() {
        let compact = #"{"name":"Ada"}"#

        XCTAssertEqual(
            CellEditorSupport.autoCopyDecision(
                displayedText: CellEditorSupport.editorPayload(for: compact),
                completeValueLoadFailed: false,
                hasAlreadyCopied: false
            ),
            .copy(CellEditorSupport.editorPayload(for: compact))
        )
    }

    func testOpeningDoesNotAutoCopyValuesLongerThanFiftyCharacters() {
        XCTAssertEqual(
            CellEditorSupport.autoCopyDecision(
                displayedText: String(repeating: "x", count: 51),
                completeValueLoadFailed: false,
                hasAlreadyCopied: false
            ),
            .skip
        )
        XCTAssertEqual(
            CellEditorSupport.autoCopyDecision(
                displayedText: String(repeating: "x", count: 50),
                completeValueLoadFailed: false,
                hasAlreadyCopied: false
            ),
            .copy(String(repeating: "x", count: 50))
        )
    }

    func testCopyHappensOnlyOnceSoLaterEditsCannotFightTheClipboard() {
        XCTAssertEqual(
            CellEditorSupport.autoCopyDecision(
                displayedText: "anything",
                completeValueLoadFailed: false,
                hasAlreadyCopied: true
            ),
            .skip
        )
    }

    func testAFailedCompleteValueReadNeverCopiesTheBoundedPreview() {
        // The preview is a *prefix* of a large value. Copying it produces a
        // value that looks complete and is not, so nothing is copied at all.
        let preview = "{\"events\":[\"open\",\"click\","

        XCTAssertEqual(
            CellEditorSupport.autoCopyDecision(
                displayedText: CellEditorSupport.editorPayload(for: preview),
                completeValueLoadFailed: true,
                hasAlreadyCopied: false
            ),
            .skip
        )
    }

    func testAnEmptyCellDoesNotClearTheClipboard() {
        XCTAssertEqual(
            CellEditorSupport.autoCopyDecision(
                displayedText: "",
                completeValueLoadFailed: false,
                hasAlreadyCopied: false
            ),
            .skip
        )
    }

    func testAWhitespaceOnlyValueIsARealValueAndIsCopied() {
        // Blank-but-present text is stored data, not the absence of it. Only a
        // genuinely empty value is skipped.
        XCTAssertEqual(
            CellEditorSupport.autoCopyDecision(
                displayedText: "   ",
                completeValueLoadFailed: false,
                hasAlreadyCopied: false
            ),
            .copy("   ")
        )
    }

    func testAFailureBeforeTheFirstCopyDoesNotUnlockALaterCopy() {
        // The one-shot flag is only set by a real copy, so a failed open leaves
        // the editor free to copy the complete value if the user retries.
        XCTAssertEqual(
            CellEditorSupport.autoCopyDecision(
                displayedText: #"{"a":1}"#,
                completeValueLoadFailed: true,
                hasAlreadyCopied: false
            ),
            .skip
        )
        XCTAssertEqual(
            CellEditorSupport.autoCopyDecision(
                displayedText: #"{"a":1}"#,
                completeValueLoadFailed: false,
                hasAlreadyCopied: false
            ),
            .copy("{\n  \"a\" : 1\n}")
        )
    }
}
