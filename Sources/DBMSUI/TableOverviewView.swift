import DBMSFFI
import SwiftUI

/// Shared copy for the overview destination's states.
public enum TableOverviewCopy {
    public static func idleDescription(tableName: String) -> String {
        "Load schema, index, and table statistics for \(tableName)."
    }
}

/// A read-only, bounded metadata screen for the selected table. Row data
/// stays in the browse workspace; this view is deliberately schema-first so a
/// user can understand a table before deciding how to inspect its rows.
public struct TableOverviewView: View {
    public let overview: ExplorerTableOverview
    public let onRefresh: () -> Void

    public init(overview: ExplorerTableOverview, onRefresh: @escaping () -> Void = {}) {
        self.overview = overview
        self.onRefresh = onRefresh
    }

    public var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                header
                stats
                properties
                columns
                indexes
            }
            .padding(24)
            .frame(maxWidth: 1_000, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .scrollContentBackground(.hidden)
        .accessibilityIdentifier("table-overview")
    }

    private var header: some View {
        HStack(alignment: .top, spacing: 12) {
            VStack(alignment: .leading, spacing: 5) {
                Label(overview.table.name, systemImage: "tablecells")
                    .font(.title2.weight(.semibold))
                Text(overview.table.database.name)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            Button {
                onRefresh()
            } label: {
                Label("Refresh metadata", systemImage: "arrow.clockwise")
            }
            .buttonStyle(.bordered)
            .accessibilityIdentifier("refresh-table-overview")
        }
    }

    private var stats: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 160), spacing: 12)], spacing: 12) {
            OverviewStatCard(
                title: "Estimated rows",
                value: OverviewFormatting.count(overview.stats.estimatedRows),
                detail: overview.stats.estimatedRows == nil ? "Not reported" : "Information schema estimate",
                systemImage: "list.number"
            )
            if overview.stats.autoIncrementNext != nil {
                OverviewStatCard(
                    title: "Auto-increment next",
                    value: OverviewFormatting.count(overview.stats.autoIncrementNext),
                    detail: "Next AUTO_INCREMENT value",
                    systemImage: "increment"
                )
            }
            OverviewStatCard(
                title: "Columns",
                value: overview.columns.count.formatted(),
                detail: "In ordinal order",
                systemImage: "rectangle.split.3x1"
            )
            OverviewStatCard(
                title: "Indexes",
                value: overview.indexes.count.formatted(),
                detail: overview.indexes.isEmpty ? "None reported" : "Named definitions",
                systemImage: "bolt.horizontal"
            )
            OverviewStatCard(
                title: "Nullable columns",
                value: overview.columns.filter(\.isNullable).count.formatted(),
                detail: "May contain NULL",
                systemImage: "questionmark.circle"
            )
        }
    }

    private var properties: some View {
        OverviewSection(title: "Table properties", systemImage: "info.circle") {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 220), alignment: .leading)], alignment: .leading, spacing: 14) {
                OverviewProperty(label: "Storage engine", value: overview.stats.engine)
                OverviewProperty(
                    label: "Charset / collation",
                    value: OverviewFormatting.characterSet(
                        collation: overview.stats.collation,
                        charset: overview.stats.charset
                    )
                )
                OverviewProperty(label: "Row format", value: overview.stats.rowFormat)
                OverviewProperty(label: "Data size", value: OverviewFormatting.bytes(overview.stats.dataLength))
                OverviewProperty(label: "Index size", value: OverviewFormatting.bytes(overview.stats.indexLength))
                OverviewProperty(label: "Total size", value: OverviewFormatting.bytes(overview.stats.totalSize))
                OverviewProperty(label: "Avg row length", value: OverviewFormatting.bytes(overview.stats.avgRowLength))
                OverviewProperty(label: "Data free (reclaimable)", value: OverviewFormatting.bytes(overview.stats.dataFree))
                OverviewProperty(label: "Created", value: overview.stats.createdAt)
                OverviewProperty(label: "Updated", value: overview.stats.updatedAt)
            }
            if let comment = overview.stats.comment, !comment.isEmpty {
                Divider()
                OverviewProperty(label: "Comment", value: comment)
            }
        }
    }

    private var columns: some View {
        OverviewSection(title: "Columns", subtitle: "\(overview.columns.count) columns", systemImage: "rectangle.split.3x1") {
            OverviewTableHeader {
                Text("#").frame(width: 32, alignment: .leading)
                Text("Name").frame(maxWidth: .infinity, alignment: .leading)
                Text("Data type").frame(width: 180, alignment: .leading)
                Text("Null").frame(width: 70, alignment: .leading)
                Text("Key").frame(width: 90, alignment: .leading)
            }
            ForEach(Array(overview.columns.enumerated()), id: \.element.id) { index, column in
                HStack(spacing: 12) {
                    Text("\(index + 1)")
                        .foregroundStyle(.tertiary)
                        .frame(width: 32, alignment: .leading)
                    HStack(spacing: 7) {
                        Text(column.name)
                            .font(.body.monospaced())
                        if column.isAutoIncrement {
                            Text("AUTO")
                                .font(.caption2.weight(.semibold).monospaced())
                                .padding(.horizontal, 5)
                                .padding(.vertical, 2)
                                .background(Theme.accentWash, in: Capsule())
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    Text(column.type)
                        .font(.body.monospaced())
                        .foregroundStyle(.secondary)
                        .frame(width: 180, alignment: .leading)
                    Text(column.isNullable ? "YES" : "NO")
                        .font(.caption.monospaced())
                        .foregroundStyle(column.isNullable ? .secondary : .primary)
                        .frame(width: 70, alignment: .leading)
                    Text(column.columnKey.isEmpty ? "—" : column.columnKey)
                        .font(.caption.weight(.medium).monospaced())
                        .foregroundStyle(column.isPrimaryKey ? .orange : .secondary)
                        .frame(width: 90, alignment: .leading)
                }
                .padding(.vertical, 8)
                .overlay(alignment: .bottom) { Divider() }
            }
        }
        .accessibilityIdentifier("table-overview-columns")
    }

    private var indexes: some View {
        OverviewSection(title: "Indexes", subtitle: "\(overview.indexes.count) definitions", systemImage: "bolt.horizontal") {
            if overview.indexes.isEmpty {
                Text("No indexes were reported for this table.")
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 8)
            } else {
                OverviewTableHeader {
                    Text("Name").frame(maxWidth: .infinity, alignment: .leading)
                    Text("Columns").frame(maxWidth: .infinity, alignment: .leading)
                    Text("Type").frame(width: 120, alignment: .leading)
                    Text("Cardinality (est.)").frame(width: 150, alignment: .leading)
                }
                ForEach(overview.indexes) { index in
                    HStack(spacing: 12) {
                        HStack(spacing: 7) {
                            Image(systemName: index.isPrimary ? "key.fill" : "bolt.horizontal")
                                .foregroundStyle(index.isPrimary ? .orange : .secondary)
                            Text(index.name)
                                .font(.body.monospaced())
                            if index.isUnique {
                                Text("UNIQUE")
                                    .font(.caption2.weight(.semibold).monospaced())
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        Text(index.columns.joined(separator: ", "))
                            .font(.body.monospaced())
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        Text(index.indexType)
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                            .frame(width: 120, alignment: .leading)
                        Text(OverviewFormatting.count(index.cardinality))
                            .font(.body.monospacedDigit())
                            .foregroundStyle(.secondary)
                            .frame(width: 150, alignment: .leading)
                    }
                    .padding(.vertical, 8)
                    .overlay(alignment: .bottom) { Divider() }
                }
            }
        }
        .accessibilityIdentifier("table-overview-indexes")
    }
}

private struct OverviewStatCard: View {
    let title: String
    let value: String
    let detail: String
    let systemImage: String

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack(spacing: 6) {
                Image(systemName: systemImage)
                    .foregroundStyle(.tint)
                    .frame(width: 28, height: 28)
                    .background(
                        Theme.accentWash,
                        in: RoundedRectangle(cornerRadius: Theme.Radius.field)
                    )
                Text(title)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Text(value)
                .font(.title3.weight(.semibold).monospacedDigit())
            Text(detail)
                .font(.caption2)
                .foregroundStyle(.tertiary)
                .lineLimit(2)
        }
        .frame(maxWidth: .infinity, minHeight: 92, alignment: .leading)
        .padding(14)
        .background(Theme.raisedBackground, in: RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.card)
                .stroke(Theme.cardStroke)
        }
    }
}

private struct OverviewSection<Content: View>: View {
    let title: String
    let subtitle: String?
    let systemImage: String
    @ViewBuilder let content: () -> Content

    init(
        title: String,
        subtitle: String? = nil,
        systemImage: String,
        @ViewBuilder content: @escaping () -> Content
    ) {
        self.title = title
        self.subtitle = subtitle
        self.systemImage = systemImage
        self.content = content
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .firstTextBaseline) {
                Label(title, systemImage: systemImage)
                    .font(.headline)
                if let subtitle {
                    Text(subtitle)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }
            VStack(alignment: .leading, spacing: 0, content: content)
                .padding(14)
                .background(Theme.sunkenBackground, in: RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous))
                .overlay {
                    RoundedRectangle(cornerRadius: 10)
                        .stroke(.quaternary)
                }
        }
    }
}

private struct OverviewProperty: View {
    let label: String
    let value: String?

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(label)
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer(minLength: 4)
            Text(value?.isEmpty == false ? value! : "—")
                .font(.body.monospaced())
                .lineLimit(2)
                .multilineTextAlignment(.trailing)
        }
    }
}

private struct OverviewTableHeader<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View {
        HStack(spacing: 12, content: content)
            .font(.caption.weight(.medium))
            .foregroundStyle(.secondary)
            .padding(.bottom, 6)
    }
}
