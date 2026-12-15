import Observation
import SwiftUI

// Plugin panels on the phone (Android's `PanelsPane.kt` and
// `AppPanelScreen.kt`): a project's panels in its hub's tabs, a
// conversation's own beside it, app-wide ones full screen from the drawer.
// All mount through a `PanelHost`, which keeps their views mounted and
// their last trees across screens of the same scope.

/// The key a panel's view is kept under: a thread panel per thread, so
/// another conversation of the project mounts its own.
func panelMountKey(_ show: String, _ scope: PanelScope, _ thread: String?) -> String {
    scope == .thread ? "\(show)@\(thread ?? "")" : show
}

/// The mounted views of one scope's panels (a project's, a conversation
/// pane's, or one app panel), their last trees, and the tab chosen. At most
/// six stay mounted; switching between two tabs is instant.
@MainActor
@Observable
final class PanelHost {
    @ObservationIgnored let machine: Machine
    @ObservationIgnored let project: String?
    /// The mounted views, by mount key.
    private(set) var live: [String: MountedView] = [:]
    /// What each mounted view was mounted or last resized with.
    @ObservationIgnored private var mounts: [String: (width: Float, height: Float, props: String)] = [:]
    @ObservationIgnored private var order: [String] = []
    @ObservationIgnored private var cache: [String: RTree] = [:]
    @ObservationIgnored private var cacheOrder: [String] = []
    /// The tab chosen (a panel's `show`).
    var selected: String?
    /// A scene open full screen.
    var expanded: ExpandedVector?

    private let maxLive = 6
    private let maxCached = 12

    init(machine: Machine, project: String?) {
        self.machine = machine
        self.project = project
    }

    func mount(_ show: String, scope: PanelScope, thread: String?, props: String, width: Float, height: Float) {
        let key = panelMountKey(show, scope, thread)
        order.removeAll { $0 == key }
        order.append(key)
        if let view = live[key], let was = mounts[key] {
            if was.props != props {
                // Other props: mount it afresh with them.
                remount(show, scope: scope, thread: thread, props: props, width: width, height: height)
            } else if (was.width, was.height) != (width, height) {
                mounts[key] = (width, height, props)
                machine.plugins.resize(view.handle, width: width, height: height)
            }
            return
        }
        let (project, thread): (String?, String?) =
            switch scope {
            case .app: (nil, nil)
            case .project: (self.project, nil)
            case .thread: (self.project, thread)
            }
        guard
            let view = machine.plugins.mountView(
                show: show, props: props, width: width, height: height, project: project, thread: thread)
        else { return }
        live[key] = view
        mounts[key] = (width, height, props)
        while order.count > maxLive {
            let oldest = order.removeFirst()
            if let gone = live.removeValue(forKey: oldest) { machine.plugins.unmount(gone.handle) }
            mounts[oldest] = nil
        }
    }

    /// Mount it afresh (Retry after it went).
    func remount(_ show: String, scope: PanelScope, thread: String?, props: String, width: Float, height: Float) {
        let key = panelMountKey(show, scope, thread)
        if let view = live.removeValue(forKey: key) { machine.plugins.unmount(view.handle) }
        mounts[key] = nil
        forget(key)
        if width > 0 && height > 0 {
            mount(show, scope: scope, thread: thread, props: props, width: width, height: height)
        }
    }

    func cached(_ key: String) -> RTree? { cache[key] }

    func keep(_ key: String, _ tree: RTree) {
        guard cache[key] !== tree else { return }
        cache[key] = tree
        cacheOrder.removeAll { $0 == key }
        cacheOrder.append(key)
        while cacheOrder.count > maxCached { cache[cacheOrder.removeFirst()] = nil }
    }

    func forget(_ key: String) {
        cache[key] = nil
        cacheOrder.removeAll { $0 == key }
    }

    var anyWaiting: Bool {
        live.values.contains { if case .gone(_, true) = $0.state { true } else { false } }
    }

    func dispose() {
        for view in live.values { machine.plugins.unmount(view.handle) }
        live.removeAll()
        mounts.removeAll()
        order.removeAll()
        cache.removeAll()
        cacheOrder.removeAll()
    }
}

/// The pane's hosts outlive the screens showing them: one per Mac and
/// scope, forgotten with the Mac.
@MainActor
final class PanelHosts {
    static let shared = PanelHosts()
    private var hosts: [String: PanelHost] = [:]

    func host(_ machine: Machine, scope: String, project: String?) -> PanelHost {
        let key = "\(machine.instanceId):\(scope)"
        if let host = hosts[key] { return host }
        let host = PanelHost(machine: machine, project: project)
        hosts[key] = host
        return host
    }

    /// Hosts of machines no longer around, and of scopes no longer shown.
    func retain(_ keep: (PanelHost, String) -> Bool) {
        for (key, host) in hosts where !keep(host, key) {
            host.dispose()
            hosts[key] = nil
        }
    }
}

/// A mounted panel, sized to its box: its tree (the last one while it
/// remounts), or calm loading, offline and gone states. Shared by the hub's
/// tabs, the conversation's pane and app panels.
struct MountedPanelView: View {
    let machine: Machine
    let host: PanelHost
    let show: String
    let scope: PanelScope
    var thread: String?
    let title: String
    var props = "{}"
    /// Room below the content for something floating over it.
    var bottomPadding: CGFloat = 0

    @State private var size: CGSize = .zero

    var body: some View {
        let key = panelMountKey(show, scope, thread)
        let width = Float(size.width.rounded())
        let height = Float(size.height.rounded())
        let offline = !machine.connection.isConnected
        let view = host.live[key]
        Group {
            switch view?.state ?? .loading {
            case .ready(let tree):
                PanelTreeContent(
                    tree: tree, machine: machine, view: view, host: host, title: title, offline: offline,
                    bottomPadding: bottomPadding
                )
                .onAppear { host.keep(key, tree) }
                .onChange(of: tree.rev) { _, _ in host.keep(key, tree) }
            case .loading:
                if let cached = host.cached(key) {
                    PanelTreeContent(
                        tree: cached, machine: machine, view: nil, host: host, title: title, offline: offline,
                        bottomPadding: bottomPadding)
                } else if offline {
                    PanelsOfflineState(body: PluginStrings.offlineOne(title)) { machine.retry() }
                } else {
                    PanelsLoadingState(label: PluginStrings.loadingOne(title))
                }
            case .gone(let reason, let waiting):
                if waiting {
                    PanelsLoadingState(label: PluginStrings.loadingOne(title))
                } else {
                    PanelsGoneState(title: PluginStrings.unavailable(title), reason: reason) {
                        host.remount(show, scope: scope, thread: thread, props: props, width: width, height: height)
                    }
                    .onAppear { host.forget(key) }
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        // Measured as if the keyboard weren't up, so it showing doesn't
        // resize the view on the Mac (the content still makes room for it).
        .background {
            Color.clear
                .onGeometryChange(for: CGSize.self, of: { $0.size }) { size = $0 }
                .ignoresSafeArea(.keyboard)
        }
        .onChange(of: "\(key)|\(width)x\(height)|\(props)", initial: true) { _, _ in
            guard width > 0 && height > 0 else { return }
            host.mount(show, scope: scope, thread: thread, props: props, width: width, height: height)
        }
    }
}

/// A panel's tree, under the offline strip and a refused capability's
/// banner. A tree that scrolls itself gets the whole box; another goes in a
/// scroll view, so a tall one never clips.
private struct PanelTreeContent: View {
    let tree: RTree
    let machine: Machine
    let view: MountedView?
    let host: PanelHost
    let title: String
    let offline: Bool
    let bottomPadding: CGFloat

    var body: some View {
        VStack(spacing: 0) {
            if offline {
                HStack(spacing: 6) {
                    Image(systemName: "icloud.slash").font(.caption2)
                    Text(PluginStrings.offlineCached).font(.caption2)
                }
                .foregroundStyle(HalColors.textFaint)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 14)
                .padding(.vertical, 6)
                .background(HalColors.surfaceOpaque)
                HalDivider()
            }
            if let view, let notice = view.refused {
                CapabilityRefusedBanner(notice: notice) { view.refused = nil }
                    .transition(.move(edge: .top).combined(with: .opacity))
            }
            let expand: (UiScene) -> Void = { scene in
                let handle = tree.view
                let plugins = machine.plugins
                host.expanded = ExpandedVector(
                    scene: scene, title: title, copySource: nil, onHotspotAction: { plugins.action(handle, $0) })
            }
            if tree.managesVerticalScroll {
                PluginViewTree(
                    tree: tree, machine: machine, fillHeight: true, scrollEndPadding: bottomPadding,
                    onExpandVector: expand)
                .clipped()
            } else {
                ScrollView {
                    PluginViewTree(tree: tree, machine: machine, onExpandVector: expand)
                        .padding(.bottom, bottomPadding)
                }
                .scrollDismissesKeyboard(.interactively)
            }
        }
        .animation(.easeOut(duration: 0.2), value: view?.refused?.reason)
        .accessibilityElement(children: .contain)
    }
}

struct PanelsLoadingState: View {
    let label: String

    var body: some View {
        HStack(spacing: 10) {
            PulsingDot(size: 10).frame(width: 10, height: 10)
            Text(label).font(.footnote).foregroundStyle(HalColors.textFaint)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .accessibilityIdentifier("panel.loading")
    }
}

struct PanelsOfflineState: View {
    let body_: String
    let onRetry: () -> Void

    init(body: String, onRetry: @escaping () -> Void) {
        body_ = body
        self.onRetry = onRetry
    }

    var body: some View {
        VStack(spacing: 8) {
            Image(systemName: "icloud.slash").font(.system(size: 26)).foregroundStyle(HalColors.textFaint)
            Text(PluginStrings.offline).font(.headline).foregroundStyle(HalColors.textMuted)
            Text(body_).font(.subheadline).foregroundStyle(HalColors.textFaint).multilineTextAlignment(.center)
            Button {
                Haptics.click()
                onRetry()
            } label: {
                Text(PluginStrings.retry)
                    .font(.body.weight(.medium))
                    .foregroundStyle(HalColors.accent)
                    .padding(.horizontal, 12)
                    .frame(minHeight: 44)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
        .padding(32)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

private struct PanelsGoneState: View {
    let title: String
    let reason: String
    let onRetry: () -> Void

    var body: some View {
        VStack(spacing: 8) {
            Text(title).font(.headline).foregroundStyle(HalColors.textMuted)
            if !reason.isEmpty {
                Text(reason).font(.subheadline).foregroundStyle(HalColors.textFaint).lineLimit(4)
                    .multilineTextAlignment(.center)
            }
            Button {
                Haptics.click()
                onRetry()
            } label: {
                Text(PluginStrings.retry)
                    .font(.body.weight(.medium))
                    .foregroundStyle(HalColors.accent)
                    .padding(.horizontal, 12)
                    .frame(minHeight: 44)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
        .padding(32)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .accessibilityIdentifier("panel.gone")
    }
}

/// A panel's icon from the Mac (its catalog's), else the generic one.
struct PanelIcon: View {
    let machine: Machine
    let panel: PanelInfo?
    var size: CGFloat = 17
    var tint: Color = HalColors.textMuted

    var body: some View {
        MacIcon(machine: machine, name: panel?.icon, size: size, tint: tint)
    }
}

/// An icon from the Mac by name (built-in or a plugin's own), else the
/// fallback: the panel grid, or a bot for a provider.
struct MacIcon: View {
    let machine: Machine
    let name: String?
    var size: CGFloat = 17
    var tint: Color = HalColors.textMuted
    var bot = false

    var body: some View {
        if let name,
            let scene = machine.plugins.icon(name, connected: machine.connection.isConnected).scene
        {
            SceneCanvas(scene: scene, tint: tint, interactive: false).frame(width: size, height: size)
        } else if bot {
            BotGlyph().stroke(tint, style: StrokeStyle(lineWidth: max(1, size / 12), lineCap: .round, lineJoin: .round))
                .frame(width: size, height: size)
        } else {
            Image(systemName: "square.grid.2x2")
                .font(.system(size: size * 0.9))
                .foregroundStyle(tint)
                .frame(width: size, height: size)
        }
    }
}

/// The Mac's `bot` icon (a head with an antenna and two eyes), for when it
/// hasn't come (offline, or not yet): SF Symbols has no robot.
struct BotGlyph: Shape {
    func path(in rect: CGRect) -> Path {
        let u = min(rect.width, rect.height) / 24
        let at = { (x: CGFloat, y: CGFloat) in CGPoint(x: rect.minX + x * u, y: rect.minY + y * u) }
        var path = Path(roundedRect: CGRect(origin: at(4, 8), size: CGSize(width: 16 * u, height: 12 * u)), cornerRadius: 2 * u)
        for (from, to) in [((12, 8), (12, 4)), ((9, 13), (9, 15)), ((15, 13), (15, 15))] as [((CGFloat, CGFloat), (CGFloat, CGFloat))] {
            path.move(to: at(from.0, from.1))
            path.addLine(to: at(to.0, to.1))
        }
        return path
    }
}

// MARK: The conversation's panels

/// The panels beside a conversation (T-cpc9's Agents and Background, the
/// thread's own): tabs when there are several, one header when one, the
/// chosen panel below. Its host lives as long as the project's thread pane.
struct PanelsPane: View {
    let machine: Machine
    let host: PanelHost
    let projectName: String
    let thread: String
    let panels: [PanelInfo]
    let onClose: () -> Void

    @State private var showCommands = false

    var body: some View {
        let selected = panels.first { $0.show == host.selected } ?? panels.first
        let view = selected.flatMap { host.live[panelMountKey($0.show, $0.scope, thread)] }
        let commands = view?.commands ?? []
        VStack(spacing: 0) {
            Group {
                if panels.count <= 1 {
                    HStack(spacing: 0) {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(selected?.title ?? PluginStrings.panels)
                                .font(.headline).foregroundStyle(HalColors.text).lineLimit(1)
                            if !projectName.isEmpty {
                                Text(projectName).font(.caption2).foregroundStyle(HalColors.textFaint).lineLimit(1)
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.leading, 16)
                        chromeButtons(commands: commands)
                    }
                    .padding(.vertical, 8)
                    .frame(minHeight: 64)
                } else {
                    VStack(alignment: .leading, spacing: 0) {
                        if !projectName.isEmpty {
                            Text(projectName).font(.caption2).foregroundStyle(HalColors.textFaint).lineLimit(1)
                                .padding(.leading, 14).padding(.top, 8)
                        }
                        HStack(spacing: 0) {
                            ScrollView(.horizontal, showsIndicators: false) {
                                HStack(spacing: 4) {
                                    ForEach(panels, id: \.show) { panel in
                                        TabButton(title: panel.title, selected: panel.show == selected?.show) {
                                            Haptics.click()
                                            host.selected = panel.show
                                        }
                                        .accessibilityIdentifier("panels.tab")
                                    }
                                }
                                .padding(.horizontal, 8)
                            }
                            chromeButtons(commands: commands)
                        }
                    }
                    .frame(minHeight: 64, alignment: .bottom)
                }
            }
            .background(HalColors.sidebarBg, ignoresSafeAreaEdges: .top)
            HalDivider()
            if let selected {
                MountedPanelView(
                    machine: machine, host: host, show: selected.show, scope: selected.scope, thread: thread,
                    title: selected.title
                )
                .id(panelMountKey(selected.show, selected.scope, thread))
            } else if !machine.catalogLoaded && !machine.connection.isConnected {
                PanelsOfflineState(body: PluginStrings.offlineBody) { machine.retry() }
            } else if !machine.catalogLoaded || host.anyWaiting {
                PanelsLoadingState(label: PluginStrings.panelsLoading)
            } else {
                EmptyState(title: PluginStrings.panelsEmpty(projectName), message: PluginStrings.panelsEmptyBody)
            }
        }
        .background(HalCanvas())
        .sheet(isPresented: $showCommands) {
            if let selected, let view {
                PanelCommandsSheet(title: selected.title, commands: commands) {
                    machine.plugins.runCommand(view.handle, $0.name)
                }
            }
        }
        .vectorViewer(Binding(get: { host.expanded }, set: { host.expanded = $0 }))
        .onChange(of: commands.isEmpty) { _, empty in if empty { showCommands = false } }
        .accessibilityElement(children: .contain)
    }

    @ViewBuilder private func chromeButtons(commands: [UiCommand]) -> some View {
        if !commands.isEmpty {
            PanelCommandsButton {
                Haptics.click()
                showCommands = true
            }
        }
        Button {
            Haptics.click()
            onClose()
        } label: {
            Image(systemName: "xmark")
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(HalColors.textMuted)
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(PluginStrings.closePanels)
        .accessibilityIdentifier("panels.close")
        .padding(.trailing, 4)
    }
}

// MARK: App panels

/// The project a link's `panel` mounts with: none for an app panel; for a
/// project panel, the project on screen (`here`) when it serves it, else the
/// first of the Mac's `projects` it serves, else nil (the link goes to the
/// browser). A plugin's own project serves its folders too.
func linkPanelProject(_ panel: PanelInfo, here: String?, projects: [String]) -> String? {
    guard panel.scope == .project else { return nil }
    func serves(_ path: String) -> Bool {
        guard let own = panel.project else { return true }
        return path == own || path.hasPrefix(own.trimmingTrailingSlashes + "/")
    }
    if let here, serves(here) { return here }
    return projects.first(where: serves)
}

/// What's open full screen in the conversation's place: an app-wide panel
/// from the drawer (T-2o14), or the panel a web link opens in.
struct OpenAppPanel: Equatable {
    var hostId: String
    var show: String
    var title: String
    var props = "{}"
    /// A link panel's project (a project panel), else none.
    var project: String?
    /// The link it opened for: its screen has a Back button.
    var link: String?
}

/// An app-wide panel, full screen (Android's `AppPanelScreen.kt`): the
/// drawer's button, its title (and the Mac's name when there are several),
/// its ⋮ commands, and the panel.
struct AppPanelScreen: View {
    let machine: Machine
    let open: OpenAppPanel
    let showMacName: Bool
    let onOpenDrawer: () -> Void
    let onClose: () -> Void

    @State private var showCommands = false

    var body: some View {
        let scope: PanelScope = open.project != nil ? .project : .app
        let host = PanelHosts.shared.host(
            machine, scope: "app:\(open.show):\(open.project ?? ""):\(open.link ?? "")", project: open.project)
        let title = machine.appPanels().first { $0.show == open.show }?.title ?? (open.title.isEmpty ? open.show : open.title)
        let view = host.live[panelMountKey(open.show, scope, nil)]
        let commands = view?.commands ?? []
        NavigationStack {
            VStack(spacing: 0) {
                MountedPanelView(machine: machine, host: host, show: open.show, scope: scope, title: title, props: open.props)
            }
            // Over the top, taking no room: it never moves what's under a finger (#592).
            .overlay(alignment: .top) { ConnectionBanner(machine: machine) }
            .background(HalCanvas())
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    if open.link != nil {
                        Button(action: onClose) {
                            Image(systemName: "chevron.backward")
                                .foregroundStyle(HalColors.textMuted)
                        }
                        .accessibilityLabel(Strings.back)
                        .accessibilityIdentifier("appPanel.back")
                    } else {
                        Button(action: onOpenDrawer) {
                            Image(systemName: "line.3.horizontal")
                                .foregroundStyle(HalColors.textMuted)
                        }
                        .accessibilityLabel(Strings.openDrawer)
                        .accessibilityIdentifier("appPanel.drawer")
                    }
                }
                ToolbarItem(placement: .principal) {
                    VStack(spacing: 0) {
                        Text(title).font(.headline).foregroundStyle(HalColors.text).lineLimit(1)
                            .accessibilityIdentifier("appPanel.title")
                        if showMacName {
                            Text(machine.displayName).font(.caption2).foregroundStyle(HalColors.textFaint).lineLimit(1)
                        }
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    if !commands.isEmpty {
                        PanelCommandsButton {
                            Haptics.click()
                            showCommands = true
                        }
                    }
                }
            }
        }
        .sheet(isPresented: $showCommands) {
            if let view {
                PanelCommandsSheet(title: title, commands: commands) { machine.plugins.runCommand(view.handle, $0.name) }
            }
        }
        .vectorViewer(Binding(get: { host.expanded }, set: { host.expanded = $0 }))
    }
}
