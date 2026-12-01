import Observation
import SwiftUI

// Code blocks a Mac plugin draws (Mermaid, Vega-Lite…), in a conversation
// (Android's `FenceCard.kt` and `FenceBlock`): the plugin's view in the
// code's place once the block is closed, the code meanwhile and if the view
// goes. Stage 3's `CodeFence` shows `FenceBlock` for a block with a `fence`
// (T-f3mp's iOS half), with one `FenceHost` per open thread.

/// The views one thread's code blocks have mounted, and their last trees,
/// so scrolling back shows a block at once. At most 32 stay
/// mounted (the Mac allows 64 views), the longest unseen going first.
@MainActor
@Observable
final class FenceHost {
    @ObservationIgnored let machine: Machine
    @ObservationIgnored private var live: [String: (view: MountedView, width: Float)] = [:]
    @ObservationIgnored private var liveOrder: [String] = []
    @ObservationIgnored private var cache: [String: RTree] = [:]
    @ObservationIgnored private var cacheOrder: [String] = []
    /// The scene open full screen.
    var expanded: ExpandedVector?

    private let maxLive = 32
    private let maxCached = 48

    init(machine: Machine) {
        self.machine = machine
    }

    func mount(key: String, fence: FenceMount, width: Float) -> MountedView? {
        if let entry = live[key] {
            touch(&liveOrder, key)
            if entry.width != width {
                live[key] = (entry.view, width)
                machine.plugins.resize(entry.view.handle, width: width, height: 0)
            }
            return entry.view
        }
        guard let view = machine.plugins.mountView(show: fence.show, props: fence.props, width: width, height: 0)
        else { return nil }
        live[key] = (view, width)
        touch(&liveOrder, key)
        while liveOrder.count > maxLive {
            let oldest = liveOrder.removeFirst()
            if let gone = live.removeValue(forKey: oldest) { machine.plugins.unmount(gone.view.handle) }
        }
        return view
    }

    func cached(_ key: String) -> RTree? { cache[key] }

    func keep(_ key: String, tree: RTree) {
        guard cache[key] !== tree else { return }
        cache[key] = tree
        touch(&cacheOrder, key)
        while cacheOrder.count > maxCached { cache[cacheOrder.removeFirst()] = nil }
    }

    func forget(_ key: String) {
        cache[key] = nil
        cacheOrder.removeAll { $0 == key }
    }

    private func touch(_ order: inout [String], _ key: String) {
        order.removeAll { $0 == key }
        order.append(key)
    }

    /// The thread closed: every block's view goes.
    func dispose() {
        for entry in live.values { machine.plugins.unmount(entry.view.handle) }
        live.removeAll()
        liveOrder.removeAll()
        cache.removeAll()
        cacheOrder.removeAll()
    }
}

/// A closed code block a Mac plugin claims: its view once mounted (and
/// cached for scrolling back), a loading card meanwhile, the code when
/// offline or when the view goes, and full-screen zoom for its diagram.
struct FenceBlock: View {
    let language: String?
    let code: String
    let fence: FenceMount
    let host: FenceHost

    @State private var width: Float = 0
    @State private var mounted: MountedView?

    var body: some View {
        let key = "\(fence.show):\(language ?? ""):\(code.hashValue):\(code.count)"
        let connected = host.machine.connection.isConnected
        content(key: key, connected: connected)
            .frame(maxWidth: .infinity, alignment: .leading)
            .onGeometryChange(for: CGFloat.self, of: { $0.size.width }) { w in
                let whole = Float(w.rounded())
                if whole > 0 && whole != width {
                    width = whole
                    mounted = host.mount(key: key, fence: fence, width: whole)
                }
            }
            .animation(.easeOut(duration: 0.18), value: mounted?.state.tree?.rev)
    }

    @ViewBuilder private func content(key: String, connected: Bool) -> some View {
        switch mounted?.state ?? .loading {
        case .ready(let tree):
            let sceneKey = tree.hasExpandAction ? nil : tree.firstInlineScene
            VStack(alignment: .leading, spacing: 0) {
                PluginViewTree(tree: tree, machine: host.machine) { open($0, tree) }
                    .onChange(of: tree.rev, initial: true) { _, _ in host.keep(key, tree: tree) }
                if let sceneKey, let scene = host.machine.plugins.scene(sceneKey).scene {
                    ExpandVectorFooter { open(scene, tree) }
                }
            }
        case .loading:
            if let cached = host.cached(key) {
                PluginViewTree(tree: cached, machine: host.machine) { open($0, cached) }
            } else if !connected {
                PlainCodeCard(language: language, code: code, footnote: PluginStrings.diagramOffline)
            } else {
                FenceLoadingCard(language: language, code: code)
            }
        case .gone(let reason, let waiting):
            PlainCodeCard(
                language: language, code: code,
                footnote: !waiting && !reason.isEmpty ? PluginStrings.diagramUnavailable : nil
            )
            .onAppear { if !waiting { host.forget(key) } }
        }
    }

    private func open(_ scene: UiScene, _ tree: RTree) {
        let view = tree.view
        let plugins = host.machine.plugins
        host.expanded = ExpandedVector(
            scene: scene, title: tree.headerTitle ?? language, copySource: code,
            onHotspotAction: { plugins.action(view, $0) })
    }
}

/// The card a claimed block shows while its view comes: the code card's
/// frame, a Copy that works at once, and a reserved body.
struct FenceLoadingCard: View {
    let language: String?
    let code: String
    var reservedHeight: CGFloat = 180

    var body: some View {
        VStack(spacing: 0) {
            CodeCardHeader(language: language, code: code)
            Divider().overlay(HalColors.border)
            HStack(spacing: 8) {
                PulsingDot(size: 8)
                Text(PluginStrings.diagramLoading).font(.caption).foregroundStyle(HalColors.textFaint)
            }
            .frame(maxWidth: .infinity)
            .frame(height: reservedHeight)
        }
        .background(HalColors.codeBg, in: RoundedRectangle(cornerRadius: HalRadii.card))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.card).strokeBorder(HalColors.border))
        .accessibilityIdentifier("fence.loading")
    }
}

/// A code card's header: the language, and Copy (local, at once).
private struct CodeCardHeader: View {
    let language: String?
    let code: String
    @State private var copied = false

    var body: some View {
        HStack {
            Text(language.flatMap { $0.isEmpty ? nil : $0 } ?? PluginStrings.plainCode)
                .font(.caption2)
                .foregroundStyle(HalColors.textFaint)
            Spacer()
            Button {
                UIPasteboard.general.string = code
                Haptics.confirm()
                copied = true
            } label: {
                Label(copied ? PluginStrings.copied : PluginStrings.copy, systemImage: copied ? "checkmark" : "doc.on.doc")
                    .font(.caption2)
                    .foregroundStyle(copied ? HalColors.success : HalColors.textFaint)
                    .padding(.horizontal, 10)
                    .frame(minHeight: 44)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
        .padding(.leading, 12)
        .padding(.trailing, 4)
        .task(id: copied) {
            guard copied else { return }
            try? await Task.sleep(for: .seconds(1.5))
            copied = false
        }
    }
}

/// The code itself, when no plugin view shows it (offline, or gone).
/// Stage 3's `CodeFence` has the conversation's code block; this stands in
/// until they're joined.
struct PlainCodeCard: View {
    let language: String?
    let code: String
    var footnote: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            CodeCardHeader(language: language, code: code)
            Divider().overlay(HalColors.border)
            ScrollView(.horizontal, showsIndicators: false) {
                Text(code)
                    .font(.system(size: 14, design: .monospaced))
                    .foregroundStyle(HalColors.text)
                    .textSelection(.enabled)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
            }
            if let footnote {
                Divider().overlay(HalColors.border)
                Text(footnote).font(.caption2).foregroundStyle(HalColors.textFaint)
                    .padding(.horizontal, 12).padding(.vertical, 6)
            }
        }
        .background(HalColors.codeBg, in: RoundedRectangle(cornerRadius: HalRadii.card))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.card).strokeBorder(HalColors.border))
    }
}

/// An Expand row under a card whose plugin draws a diagram without its own
/// expand button, never over the drawing.
struct ExpandVectorFooter: View {
    let action: () -> Void

    var body: some View {
        HStack {
            Spacer()
            Button {
                Haptics.click()
                action()
            } label: {
                Label(PluginStrings.expand, systemImage: "arrow.up.left.and.arrow.down.right")
                    .font(.caption2)
                    .foregroundStyle(HalColors.textFaint)
                    .padding(.horizontal, 10)
                    .frame(minHeight: 44)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("fence.expand")
        }
    }
}
