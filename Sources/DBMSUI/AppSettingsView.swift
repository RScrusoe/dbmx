import SwiftUI

/// The app's Settings pane. Startup behavior is the only product preference
/// here; it persists through the same durable settings store the session
/// snapshot uses.
public struct AppSettingsView: View {
    @ObservedObject private var viewModel: ExplorerViewModel

    public init(viewModel: ExplorerViewModel) {
        self.viewModel = viewModel
    }

    public var body: some View {
        Form {
            Picker("On startup:", selection: startupModeBinding) {
                ForEach(StartupMode.allCases) { mode in
                    Text(mode.displayName).tag(mode)
                }
            }
            .pickerStyle(.radioGroup)
            .accessibilityIdentifier("startup-mode-picker")

            Text(viewModel.startupMode.explanation)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)

            Divider()

            Picker("Timestamps:", selection: timestampModeBinding) {
                ForEach(TimestampDisplayMode.allCases) { mode in
                    Text(mode.displayName).tag(mode)
                }
            }
            .accessibilityIdentifier("default-timestamp-mode-picker")

            Text("Default display for datetime columns. Copy, filter, and edit always use the canonical database value.")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(20)
        .frame(width: 420, alignment: .topLeading)
        .task {
            await viewModel.loadStartupModePreference()
            await viewModel.loadDefaultTimestampModePreference()
        }
    }

    private var startupModeBinding: Binding<StartupMode> {
        Binding(
            get: { viewModel.startupMode },
            set: { viewModel.setStartupMode($0) }
        )
    }

    private var timestampModeBinding: Binding<TimestampDisplayMode> {
        Binding(
            get: { viewModel.defaultTimestampMode },
            set: { viewModel.setDefaultTimestampMode($0) }
        )
    }
}
