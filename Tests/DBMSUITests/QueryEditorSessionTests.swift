@testable import DBMSUI
import Foundation
import XCTest

@MainActor
final class QueryEditorSessionTests: XCTestCase {
    func testStatementsAndLengthTrackEveryEdit() {
        let session = QueryEditorSession()

        session.sql = "SELECT 1; SELECT 2;"
        XCTAssertEqual(session.statements.map(\.text), ["SELECT 1", "SELECT 2"])
        XCTAssertEqual(session.utf16Length, 19)

        session.sql = "SELECT 3"
        XCTAssertEqual(session.statements.map(\.text), ["SELECT 3"])
        XCTAssertEqual(session.utf16Length, 8)
    }

    func testCachedCaretLookupMatchesSourceLookupAtEveryOffset() {
        let source = "SELECT 'a;b'; -- note\nSELECT 2;\n\n  SELECT 3"
        let session = QueryEditorSession()
        session.sql = source

        for offset in 0...session.utf16Length {
            XCTAssertEqual(
                SQLStatementSplitter.statement(
                    containingUTF16Offset: offset,
                    in: session.statements,
                    utf16Length: session.utf16Length
                ),
                SQLStatementSplitter.statement(containingUTF16Offset: offset, in: source),
                "offset \(offset)"
            )
        }
    }

    func testEmptySessionHasNoStatementAtAnyCaret() {
        let session = QueryEditorSession()

        XCTAssertNil(SQLStatementSplitter.statement(
            containingUTF16Offset: 0,
            in: session.statements,
            utf16Length: session.utf16Length
        ))
    }
}
