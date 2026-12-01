import SwiftUI

/// A project panel open in its hub tab (stage 4, T-5owc, replaces this
/// file): the plugin's view, mounted on the Mac. A placeholder until then.
struct ProjectPanelView: View {
    let machine: Machine
    let project: String
    let panel: PanelInfo

    var body: some View {
        EmptyState(title: panel.title, message: Strings.panelComing)
            .accessibilityIdentifier("panel.placeholder")
    }
}

/// A panel's icon: its built-in icon from the Mac comes with plugin views
/// (stage 4); until then, the generic one.
struct PanelIcon: View {
    let machine: Machine
    let panel: PanelInfo?

    var body: some View {
        Image(systemName: "square.grid.2x2")
    }
}
