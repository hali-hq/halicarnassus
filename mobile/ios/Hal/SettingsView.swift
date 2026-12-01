import SwiftUI

/// Settings, from the drawer: so far the paired Macs, each with its own
/// Unpair (Android's Settings lists them the same way). Appearance and
/// notifications come with their stages.
struct SettingsView: View {
    let hub: Hub
    @Environment(\.dismiss) private var dismiss
    @State private var unpairing: Machine?

    var body: some View {
        NavigationStack {
            List {
                Section(Strings.macs) {
                    ForEach(hub.machines) { machine in
                        HStack(spacing: 12) {
                            MacBadge(
                                name: machine.displayName, connection: machine.connection, size: 32,
                                background: Color(uiColor: .secondarySystemGroupedBackground))
                            VStack(alignment: .leading, spacing: 2) {
                                Text(machine.displayName)
                                Text(connectionLine(machine.connection))
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Button(Strings.unpair, role: .destructive) { unpairing = machine }
                                .buttonStyle(.borderless)
                                .accessibilityLabel("\(Strings.unpair) \(machine.displayName)")
                                .accessibilityIdentifier("settings.unpair")
                        }
                    }
                }
            }
            .navigationTitle(Strings.settings)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(Strings.done) { dismiss() }
                        .accessibilityIdentifier("settings.done")
                }
            }
            .confirmationDialog(
                Strings.unpairTitle,
                isPresented: Binding(get: { unpairing != nil }, set: { if !$0 { unpairing = nil } }),
                titleVisibility: .visible, presenting: unpairing
            ) { machine in
                Button(Strings.unpair, role: .destructive) {
                    // The last one: back to pairing, with nothing to settle.
                    if hub.machines.count == 1 { dismiss() }
                    machine.unpair()
                }
                .accessibilityIdentifier("settings.confirmUnpair")
            } message: { machine in
                Text(Strings.unpairBody(machine.displayName))
            }
        }
    }
}
