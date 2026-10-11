import DBMSFFI
import Foundation

/// One parsed JSON value shaped for recursive tree rendering. Object keys are
/// sorted so a given document always renders identically.
public enum RowDetailJSONValue: Equatable, Sendable {
    case null
    case boolean(Bool)
    case number(String)
    case string(String)
    case array([RowDetailJSONValue])
    case object([RowDetailJSONObjectMember])

    public var isContainer: Bool {
        switch self {
        case .array, .object: true
        case .null, .boolean, .number, .string: false
        }
    }

    public var childCount: Int {
        switch self {
        case let .array(items): items.count
        case let .object(members): members.count
        case .null, .boolean, .number, .string: 0
        }
    }
}

/// Plain text of one rendered tree row, split into the parts a selection
/// actually copies.
///
/// The tree draws each row as a single attributed run so a drag selects the
/// whole line, because SwiftUI text selection cannot cross sibling `Text`
/// views. This type is the text behind that run, kept separate from the
/// styling so the copy contract is verifiable: what a drag lifts out of the
/// panel is exactly `text`, and it must stay readable and parseable.
public struct RowDetailJSONNodeText: Equatable, Sendable {
    public let key: String?
    public let value: String

    public init(key: String?, value: String) {
        self.key = key
        self.value = value
    }

    /// The row as it appears on screen, and as it lands on the clipboard when
    /// the user drags across it.
    public var line: String {
        guard let key else { return value }
        return "\(key) \(value)"
    }

    /// Scalar display text for a node. Strings keep their quotes so a lifted
    /// row is still valid JSON; the root of a document has no key, and a
    /// container's `summary` is its child count in braces or brackets.
    public static func leafValue(for value: RowDetailJSONValue) -> String {
        switch value {
        case .null:
            return "null"
        case let .boolean(isPositive):
            return isPositive ? "true" : "false"
        case let .number(text):
            return text
        case let .string(text):
            return "\"\(text)\""
        case let .array(items):
            return "[\(items.count)]"
        case let .object(members):
            return "{\(members.count)}"
        }
    }

    /// The row for any node, container or leaf.
    public static func row(key: String?, value: RowDetailJSONValue) -> RowDetailJSONNodeText {
        RowDetailJSONNodeText(key: key, value: leafValue(for: value))
    }
}

public struct RowDetailJSONObjectMember: Equatable, Sendable, Identifiable {
    public let key: String
    public let value: RowDetailJSONValue

    public var id: String { key }

    public init(key: String, value: RowDetailJSONValue) {
        self.key = key
        self.value = value
    }
}

/// Decides whether a row-detail field can render as an expandable JSON tree.
///
/// Typed JSON columns skip the completeness flag and the byte cap because
/// their connector type already declares structured intent; every candidate,
/// typed or heuristic, must still strictly parse as a JSON object or array so
/// a truncated or malformed preview degrades to raw text instead of showing
/// a broken tree.
public enum RowDetailJSONDetector {
    /// Heuristic (TEXT/VARCHAR) candidates above this UTF-8 size stay raw.
    /// 1 MiB bounds the cost of parsing and of holding the parsed tree.
    public static let maximumHeuristicValueBytes = 1_048_576

    public static func isTreeEligible(
        columnType: String,
        value: String,
        isComplete: Bool
    ) -> Bool {
        guard parsesAsObjectOrArray(value) else { return false }
        guard !isTypedJSONColumn(columnType) else { return true }
        return isComplete && value.utf8.count <= maximumHeuristicValueBytes
    }

    /// Single-parse form of `isTreeEligible` + `makeTree`: parses the value
    /// once and returns the renderable tree only when eligibility holds.
    /// The result matches `makeTree(from:)` when `isTreeEligible` is true,
    /// and nil otherwise, without serializing the bytes twice.
    public static func treeIfEligible(
        columnType: String,
        value: String,
        isComplete: Bool
    ) -> RowDetailJSONValue? {
        guard let tree = convert(value), tree.isContainer else { return nil }
        guard !isTypedJSONColumn(columnType) else { return tree }
        guard isComplete, value.utf8.count <= maximumHeuristicValueBytes else { return nil }
        return tree
    }

    public static func isTypedJSONColumn(_ type: String) -> Bool {
        let normalized = type.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return normalized == "json" || normalized == "jsonb"
    }

    /// Builds a renderable tree from text known (or suspected) to hold a JSON
    /// object or array. Nil for anything else, including scalar JSON values.
    public static func makeTree(from text: String) -> RowDetailJSONValue? {
        guard let tree = Self.convert(text), tree.isContainer else { return nil }
        return tree
    }

    static func parsesAsObjectOrArray(_ value: String) -> Bool {
        CellEditorSupport.isStructuredJSON(value)
    }

    private static func convert(_ text: String) -> RowDetailJSONValue? {
        guard
            let data = normalizedData(text),
            let object = try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed])
        else { return nil }
        return convertAny(object)
    }

    private static func normalizedData(_ value: String) -> Data? {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        return trimmed.data(using: .utf8)
    }

    private static func convertAny(_ any: Any) -> RowDetailJSONValue {
        switch any {
        case is NSNull:
            .null
        case let number as NSNumber:
            isBooleanNumber(number) ? .boolean(number.boolValue) : .number(number.stringValue)
        case let string as String:
            .string(string)
        case let items as [Any]:
            .array(items.map(convertAny))
        case let members as [String: Any]:
            .object(
                members.keys.sorted().map { key in
                    RowDetailJSONObjectMember(key: key, value: convertAny(members[key] ?? NSNull()))
                }
            )
        default:
            .string(String(describing: any))
        }
    }

    private static func isBooleanNumber(_ number: NSNumber) -> Bool {
        CFGetTypeID(number) == CFBooleanGetTypeID()
    }
}
