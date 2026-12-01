import SwiftUI

/// The views a project's hub tabs mount: one host per Mac and project.
@MainActor
func projectPanelHost(_ machine: Machine, _ project: String) -> PanelHost {
    PanelHosts.shared.host(machine, scope: "project:\(project)", project: project)
}

/// A project panel open in its hub tab: the plugin's view, mounted on the
/// Mac for the project, kept mounted while the hub shows the project.
struct ProjectPanelView: View {
    let machine: Machine
    let project: String
    let panel: PanelInfo
    /// Room below its content for the floating tab bar.
    var bottomPadding: CGFloat = 0

    var body: some View {
        let host = projectPanelHost(machine, project)
        MountedPanelView(
            machine: machine, host: host, show: panel.show, scope: .project, title: panel.title,
            bottomPadding: bottomPadding
        )
        .id(panel.show)
        .vectorViewer(Binding(get: { host.expanded }, set: { host.expanded = $0 }))
    }
}

/// Reorders a project's hub tabs with Move up and Move down, or back to the
/// catalog's order (Android's `CustomizeTabsSheet`).
struct CustomizeTabsSheet: View {
    let machine: Machine
    let order: [String]
    let defaultOrder: [String]
    let panels: [PanelInfo]
    let onChange: ([String]) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let overflows = order.count > tabBarSlots
        let inBar = overflows ? tabBarSlots - 1 : order.count
        NavigationStack {
            List {
                Section {
                    Text(overflows ? PluginStrings.customizeBodyMore : PluginStrings.customizeBody)
                        .font(.subheadline)
                        .foregroundStyle(HalColors.textMuted)
                        .listRowBackground(Color.clear)
                }
                ForEach(overflows ? [0..<inBar, inBar..<order.count] : [0..<order.count], id: \.lowerBound) { range in
                    Section(overflows ? (range.lowerBound == 0 ? PluginStrings.inBar : PluginStrings.inMore) : "") {
                        ForEach(range, id: \.self) { index in row(index) }
                    }
                }
            }
            .scrollContentBackground(.hidden)
            .background(HalColors.menuBg)
            .navigationTitle(PluginStrings.customizeTabs)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button(PluginStrings.resetTabs) {
                        Haptics.click()
                        onChange(defaultOrder)
                    }
                    .disabled(order == defaultOrder)
                    .accessibilityIdentifier("customize.reset")
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(Strings.done) { dismiss() }
                        .accessibilityIdentifier("customize.done")
                }
            }
        }
        .presentationDetents([.large])
    }

    private func row(_ index: Int) -> some View {
        let tab = order[index]
        let panel = panels.first { $0.show == tab }
        let title = panel?.title ?? Strings.tabThreads
        return HStack(spacing: 12) {
            Group {
                if tab == threadsTab {
                    Image(systemName: "bubble.left.and.bubble.right").foregroundStyle(HalColors.textMuted)
                } else {
                    PanelIcon(machine: machine, panel: panel, size: 18)
                }
            }
            .frame(width: 34, height: 34)
            .background(HalColors.surfaceHover, in: RoundedRectangle(cornerRadius: HalRadii.item))
            Text(title).foregroundStyle(HalColors.text).lineLimit(1)
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityIdentifier("customize.title")
            moveButton(up: true, title: title, enabled: index > 0) { onChange(moveTab(order, index, by: -1)) }
            moveButton(up: false, title: title, enabled: index < order.count - 1) {
                onChange(moveTab(order, index, by: 1))
            }
        }
        .frame(minHeight: 52)
        .listRowBackground(HalColors.surfaceHover.opacity(0.5))
    }

    private func moveButton(up: Bool, title: String, enabled: Bool, action: @escaping () -> Void) -> some View {
        Button {
            Haptics.click()
            action()
        } label: {
            Image(systemName: up ? "chevron.up" : "chevron.down")
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(enabled ? HalColors.textMuted : HalColors.textFaint.opacity(0.4))
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(!enabled)
        .accessibilityLabel(up ? PluginStrings.moveUp(title) : PluginStrings.moveDown(title))
        .accessibilityIdentifier(up ? "customize.up" : "customize.down")
    }
}
