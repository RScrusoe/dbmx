import DBMSDomain
import XCTest

final class CatalogSearchPerfTests: XCTestCase {
    private let words = [
        "account", "tenant", "appointment", "automation", "candidate", "invoice", "job", "line",
        "member", "order", "payment", "placement", "product", "receipt", "schedule", "survey",
        "task", "template", "user", "workflow",
    ]

    private func catalog(tables: Int) -> [String] {
        (0..<tables).map { index in
            "\(words[index % words.count])_\(words[(index / 7) % words.count])_\(index)"
        }
    }

    private func measure(_ label: String, names: [String], query: String) {
        let items = names.map { Entry(name: $0) }
        let samples = (0..<15).map { _ -> Double in
            let start = DispatchTime.now().uptimeNanoseconds
            _ = CatalogSearch.filter(items, name: \.name, query: query)
            return Double(DispatchTime.now().uptimeNanoseconds - start) / 1000.0
        }
        let medianUs = samples.sorted()[samples.count / 2]
        let matches = CatalogSearch.filter(items, name: \.name, query: query).count
        print("perf1 swift catalog_search \(label) tables=\(names.count) query=\"\(query)\" matches=\(matches) median_us=\(medianUs)")
    }

    private struct Entry {
        let name: String
    }

    func testCatalogFilterCostPerKeystroke() {
        for tableCount in [500, 5000] {
            let names = catalog(tables: tableCount)
            measure("prefix", names: names, query: "a")
            measure("two_tokens", names: names, query: "auto work")
            measure("no_match", names: names, query: "zzzz")
        }
    }
}
