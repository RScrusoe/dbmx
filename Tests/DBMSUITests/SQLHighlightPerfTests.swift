@testable import DBMSUI
import AppKit
import XCTest

final class SQLHighlightPerfTests: XCTestCase {
    private let statement = "SELECT u.id, u.email, o.total FROM users u JOIN orders o ON o.user_id = u.id WHERE o.total > 10 AND u.email LIKE '%x%'; -- note\n"

    private func buffer(statements: Int) -> String {
        String(repeating: statement, count: statements)
    }

    private func measure(_ label: String, statements: Int) {
        let text = buffer(statements: statements)
        let storage = NSTextStorage(string: text)
        let tokens = SQLHighlighter.tokens(in: text)
        for _ in 0..<3 {
            SQLHighlighter.apply(SQLHighlighter.tokens(in: text), to: storage, base: [:])
        }

        let tokenizeUs = medianMicroseconds { _ = SQLHighlighter.tokens(in: text) }
        let applyUs = medianMicroseconds { SQLHighlighter.apply(tokens, to: storage, base: [:]) }

        print("perf1 swift sql_highlight \(label) chars=\(text.utf16.count) tokens=\(tokens.count) tokenize_us=\(tokenizeUs) apply_us=\(applyUs)")
    }

    /// Median rather than mean: a single busy-machine sample otherwise skews
    /// the figure by more than the change being measured.
    private func medianMicroseconds(_ work: () -> Void) -> Double {
        let samples = (0..<15).map { _ -> Double in
            let start = DispatchTime.now().uptimeNanoseconds
            work()
            return Double(DispatchTime.now().uptimeNanoseconds - start) / 1000.0
        }
        return samples.sorted()[samples.count / 2]
    }

    func testHighlightCostAcrossBufferSizes() {
        measure("small", statements: 10)
        measure("medium", statements: 300)
        measure("large", statements: 3000)
    }
}
