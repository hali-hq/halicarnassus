#if DEBUG
    import SwiftUI

    /// `-hal-debug-panel <show>`: that panel, full screen, once a Mac is paired.
    struct DebugPanelCover: ViewModifier {
        let hub: Hub
        @State private var show = UserDefaults.standard.string(forKey: "hal-debug-panel")

        func body(content: Content) -> some View {
            content.fullScreenCover(
                isPresented: Binding(get: { show != nil && !hub.machines.isEmpty }, set: { if !$0 { show = nil } })
            ) {
                if let show, let machine = hub.active.flatMap(hub.machine) ?? hub.machines.first {
                    DebugPanelScreen(machine: machine, show: show) { self.show = nil }
                }
            }
        }
    }

    /// Debug builds: a panel mounted on its own, full screen, with no
    /// project or thread (`-hal-debug-panel panel:fake/kitchen-sink`), to
    /// see every node kind the fake host's kitchen sink draws, its nested
    /// slots among them. Android's `DebugPluginPanelDialog`.
    struct DebugPanelScreen: View {
        let machine: Machine
        let show: String
        let onDismiss: () -> Void

        var body: some View {
            let host = PanelHosts.shared.host(machine, scope: "debug:\(show)", project: nil)
            NavigationStack {
                MountedPanelView(machine: machine, host: host, show: show, scope: .app, title: show)
                    .background(HalColors.appBg)
                    .navigationTitle(show)
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button(PluginStrings.close) {
                                host.dispose()
                                onDismiss()
                            }
                            .accessibilityIdentifier("debugPanel.close")
                        }
                    }
            }
            .vectorViewer(Binding(get: { host.expanded }, set: { host.expanded = $0 }))
        }
    }
#endif
