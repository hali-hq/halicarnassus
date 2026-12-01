import SwiftUI

/// A panel another panel shows (`UiKind.Slot`, T-dh55; Android's
/// `PluginSlot.kt`): a view of its own on the Mac, mounted for the parent's
/// slot once the box has a width, and drawn inside it. Its size comes from
/// the box, not from what it draws: the box's width, and its height unless
/// `fit` (or it's in a vertical scroller), where it's as tall as it draws
/// (height 0). Its taps go to its own view. It's unmounted when the slot
/// leaves the tree or shows something else; the core drops it with its
/// parent.
struct PluginSlotView: View {
    let machine: Machine
    let parentView: UInt64
    let id: String
    let show: String
    let props: String
    let fit: Bool
    let onExpandVector: ((UiScene) -> Void)?

    @State private var mounted: MountedView?
    @State private var size: CGSize = .zero

    var body: some View {
        // Whole points, so sub-point jitter doesn't resize it on the Mac.
        let width = Float(size.width.rounded())
        let height = fit ? 0 : Float(size.height.rounded())
        Group {
            switch mounted?.state ?? .loading {
            case .ready(let tree):
                PluginViewTree(tree: tree, machine: machine, fillHeight: !fit, onExpandVector: onExpandVector)
            case .gone(let reason, let waiting):
                if waiting {
                    loading
                } else {
                    Text(PluginStrings.slotGone(reason))
                        .font(.caption2)
                        .foregroundStyle(HalColors.textFaint)
                        .padding(.vertical, 6)
                }
            case .loading:
                loading
            }
        }
        .frame(maxWidth: .infinity, maxHeight: fit ? nil : .infinity, alignment: .topLeading)
        .onGeometryChange(for: CGSize.self, of: { $0.size }, action: { size = $0 })
        .onChange(of: "\(show)\u{0}\(props)\u{0}\(width > 0)") { _, _ in remount(width: width, height: height) }
        .onChange(of: width) { _, _ in resize(width: width, height: height) }
        .onChange(of: height) { _, _ in resize(width: width, height: height) }
        .onAppear { remount(width: width, height: height) }
        .onDisappear(perform: unmount)
        .accessibilityElement(children: .contain)
    }

    private var loading: some View {
        PulsingDot(size: 8).frame(maxWidth: .infinity).frame(height: 48)
    }

    private func remount(width: Float, height: Float) {
        unmount()
        guard width > 0 else { return }
        mounted = machine.plugins.mountSlot(
            parent: parentView, slot: id, show: show, props: props, width: width, height: height)
    }

    private func resize(width: Float, height: Float) {
        // Not mounted yet: it mounts once it has a width (the change above).
        guard let mounted, width > 0 else { return }
        machine.plugins.resize(mounted.handle, width: width, height: height)
    }

    private func unmount() {
        if let mounted { machine.plugins.unmount(mounted.handle) }
        mounted = nil
    }
}
