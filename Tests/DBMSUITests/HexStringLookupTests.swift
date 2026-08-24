@testable import DBMSFFI
import Foundation
import XCTest

/// The lookup-table hex encoder must stay byte-identical to the original
/// `String(format: "%02x")` map+join implementation, including case.
final class HexStringLookupTests: XCTestCase {
    private func referenceHex(_ data: Data) -> String {
        guard !data.isEmpty else { return "0x" }
        return "0x" + data.map { String(format: "%02x", $0) }.joined()
    }

    private func assertMatchesReference(
        _ data: Data,
        file: StaticString = #filePath,
        line: UInt = #line
    ) {
        let cell = ExplorerTableCell.bytes(data, truncated: false)
        XCTAssertEqual(cell.displayText, referenceHex(data), file: file, line: line)
    }

    func testEmptyDataRendersBarePrefix() {
        XCTAssertEqual(ExplorerTableCell.bytes(Data(), truncated: false).displayText, "0x")
    }

    func testZeroAndBoundaryBytes() {
        assertMatchesReference(Data([0x00]))
        assertMatchesReference(Data([0x00, 0x01, 0x0a, 0x0f]))
        assertMatchesReference(Data([0xff, 0xfe, 0x80, 0x7f]))
        assertMatchesReference(Data(repeating: 0x00, count: 1024))
    }

    func testMaximumBoundedPreviewLength() {
        assertMatchesReference(Data((0..<1024).map { UInt8($0 % 256) }))
    }

    func testRandomBuffersMatchReference() {
        var generator = SystemRandomNumberGenerator()
        for length in [1, 2, 3, 7, 16, 64, 255] {
            let buffer = (0..<length).map { _ in UInt8.random(in: .min ... .max, using: &generator) }
            assertMatchesReference(Data(buffer))
        }
    }

    func testOutputIsLowercase() {
        let text = ExplorerTableCell.bytes(Data([0xDE, 0xAD, 0xBE, 0xEF]), truncated: false).displayText
        XCTAssertEqual(text, "0xdeadbeef")
        XCTAssertNil(text.dropFirst(2).first(where: { $0.isUppercase }))
    }
}
