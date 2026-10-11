import XCTest
@testable import DBMSFFI
#if canImport(my_dbms_ffi)
import my_dbms_ffi
#endif

final class PageDecodePerfTests: XCTestCase {
    #if canImport(my_dbms_ffi)
    private let rows = 500
    private let columns = 30

    private func chunk(kind: ColumnKind, text: String? = nil, ints: Bool = false, floats: Bool = false) -> ColumnChunk {
        ColumnChunk(
            kind: kind,
            nullBitmap: Data(),
            int64Values: ints ? (0..<rows).map { Int64($0) } : [],
            float64Values: floats ? (0..<rows).map { Double($0) * 1.5 } : [],
            stringValues: text.map { t in (0..<rows).map { "\(t)\($0)" } } ?? [],
            binaryValues: [],
            truncatedBitmap: Data()
        )
    }

    private func page(_ chunks: [ColumnChunk]) -> TablePageRecord {
        TablePageRecord(
            columns: nil, columnChunks: chunks, offset: 0, pageSize: 500, hasMore: false,
            connectionAcquireMs: 0, metadataMs: 0, queryDecodeMs: 0, poolReused: true,
            rowCount: UInt32(rows), columnCount: UInt32(chunks.count), schemaGeneration: 1, effectiveSort: nil
        )
    }

    private func measure(_ label: String, _ record: TablePageRecord) {
        for _ in 0..<20 { _ = explorerTableCells(record) }
        let iterations = 200
        let start = DispatchTime.now().uptimeNanoseconds
        var sink = 0
        for _ in 0..<iterations { sink &+= explorerTableCells(record).count }
        let elapsed = DispatchTime.now().uptimeNanoseconds - start
        print("perf1 swift record->cells \(label) rows=\(rows) cols=\(columns) per_call_us=\(Double(elapsed) / Double(iterations) / 1000.0) sink=\(sink)")
    }

    func testMixedTypePage() {
        let chunks = (0..<columns).map { i -> ColumnChunk in
            switch i % 5 {
            case 0: return chunk(kind: .signedInteger, ints: true)
            case 1: return chunk(kind: .floatingPoint, floats: true)
            case 2: return chunk(kind: .text, text: "name-")
            case 3: return chunk(kind: .decimal, text: "12345.67")
            default: return chunk(kind: .dateTime, text: "2024-01-15 10:11:12.")
            }
        }
        measure("mixed", page(chunks))
    }

    func testWideTextPage() {
        let long = String(repeating: "x", count: 400)
        measure("wide_text", page((0..<columns).map { _ in chunk(kind: .text, text: long) }))
    }
    #endif
}
