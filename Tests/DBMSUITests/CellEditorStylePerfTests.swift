@testable import DBMSUI
import AppKit
import XCTest

/// Telemetry, not a gate: the cell editor styles the whole value on open and
/// once typing settles, so the cost of a full pass is the number that decides
/// whether a large JSON cell stays responsive. The figures are printed for the
/// delivery notes rather than asserted, because machine speed varies.
@MainActor
final class CellEditorStylePerfTests: XCTestCase {
    private func json(bytes target: Int) -> String {
        let item = #"{"id":"9d9de6a9-39d7-485f-aaa8f-03050be9d1bd","entity_type":"bh_candidate","process_event_audit_id":3735135,"utm_term":"global_term","body":"fallback sms test post application"}"#
        let count = max(1, target / item.utf8.count)
        return "{\"rows\":[" + Array(repeating: item, count: count).joined(separator: ",") + "]}"
    }

    private func medianMicroseconds(_ work: () -> Void) -> Double {
        let samples = (0..<9).map { _ -> Double in
            let start = DispatchTime.now().uptimeNanoseconds
            work()
            return Double(DispatchTime.now().uptimeNanoseconds - start) / 1000.0
        }
        return samples.sorted()[samples.count / 2]
    }

    func testFullStylePassCostAcrossValueSizes() {
        let font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
        let scheme = CellEditorColorScheme.resolved(for: NSAppearance(named: .darkAqua)!)

        for (label, target) in [("small", 2_000), ("medium", 32_000), ("large", 256_000)] {
            let text = json(bytes: target)
            let tokens = JSONHighlighter.tokens(in: text)
            let storage = NSTextStorage(string: text)
            let ranges = CellEditorSupport.findMatchNSRanges(in: text, query: "needle")

            let tokenizeUs = medianMicroseconds { _ = JSONHighlighter.tokens(in: text) }
            let applyUs = medianMicroseconds {
                CellEditorStyling.apply(
                    to: storage,
                    text: text,
                    isJSONMode: true,
                    matchRanges: ranges,
                    scheme: scheme,
                    font: font
                )
            }
            print(
                "perf1 swift cell_editor_style \(label) chars=\(text.utf16.count) "
                    + "tokens=\(tokens?.count ?? 0) tokenize_us=\(tokenizeUs) apply_us=\(applyUs)"
            )
        }
    }
}
