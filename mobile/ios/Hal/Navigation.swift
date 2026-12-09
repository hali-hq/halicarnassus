import Observation
import SwiftUI

/// What slides over the Project Hub: a conversation, or a new thread being
/// drafted. Stage 3 fills in their screens (`ThreadScreen`, `NewThreadScreen`).
enum Foreground: Equatable {
    case thread(hostId: String, threadId: String)
    case newThread(hostId: String, project: String, draftId: UUID)
    /// An archived thread, read only, at its archiving `archiveGen`.
    case archived(OpenArchivedThread)

    var hostId: String {
        switch self {
        case .thread(let hostId, _), .newThread(let hostId, _, _): hostId
        case .archived(let open): open.hostId
        }
    }
}

/// An archived thread opened from its project's hub.
struct OpenArchivedThread: Equatable {
    var hostId: String
    var threadId: String
    var archiveGen: UInt64
    var title: String?
    var archivedAt: Int64?
    var project: String
}

/// A thread on one Mac.
struct OpenThreadKey: Equatable {
    var hostId: String
    var threadId: String
}

/// A project on one Mac: the hub on screen.
struct OpenProject: Equatable {
    var hostId: String
    var path: String
}

/// What's pushed over everything as a sheet.
enum Sheet: String, Identifiable {
    case settings
    case addMac

    var id: String { rawValue }
}

/// The pairing screen until a Mac is paired, then the Macs.
struct RootView: View {
    let hub: Hub
    let tabPrefs: ProjectTabPrefs

    var body: some View {
        Group {
            switch hub.phase {
            case .loading:
                PulsingDot(size: 10, color: HalColors.textFaint, label: Strings.loading).frame(width: 10, height: 10)
            case .unreadable(let locked):
                // Scrolls at large text sizes, so both buttons stay reachable.
                GeometryReader { proxy in
                    ScrollView {
                        VStack(spacing: 16) {
                            Text(locked ? Strings.storeUnreadable : Strings.storeFailed)
                                .foregroundStyle(HalColors.text)
                                .multilineTextAlignment(.center)
                                .fixedSize(horizontal: false, vertical: true)
                                .accessibilityIdentifier("store.unreadable")
                            Button(Strings.tryAgain, action: hub.retryLoad)
                                .buttonStyle(.halPrimary)
                                .accessibilityIdentifier("store.retry")
                            Button(Strings.forgetAndPair, role: .destructive, action: hub.forgetAll)
                                .buttonStyle(HalSecondaryButtonStyle(tint: HalColors.danger))
                                .accessibilityIdentifier("store.forget")
                        }
                        .frame(maxWidth: 480)
                        .padding(32)
                        .frame(maxWidth: .infinity, minHeight: proxy.size.height)
                    }
                    .scrollBounceBehavior(.basedOnSize)
                }
            case .ready:
                if hub.machines.isEmpty {
                    PairView(hub: hub, firstPairing: true)
                } else {
                    PairedNav(hub: hub, tabPrefs: tabPrefs)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(HalCanvas())
        .tint(HalColors.accent)
        #if DEBUG
            // Its own view: a second presentation on PairedNav (beside Add
            // Mac's sheet) can keep that sheet from showing.
            .modifier(DebugPanelCover(hub: hub))
        #endif
        // Plugin views come in the app's colors, light or dark.
        // iOS flips the appearance while it snapshots a backgrounded app:
        // only an active app's counts.
        .onChange(of: colorScheme, initial: true) { _, scheme in
            if scenePhase == .active { hub.setAppearance(dark: scheme == .dark, variant: variant) }
        }
        .onChange(of: variant) { _, variant in
            if scenePhase == .active { hub.setAppearance(dark: colorScheme == .dark, variant: variant) }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { hub.setAppearance(dark: colorScheme == .dark, variant: variant) }
        }
    }

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.halVariant) private var variant
    @Environment(\.scenePhase) private var scenePhase
}

/// Where the conversation sliding over the hub is: on screen, or slid away
/// to the right (kept, to slide back), and how far a drag has taken it.
/// Its own object so a drag redraws only the pane's offset
/// (`SlidingForeground`), not the screens.
@MainActor
@Observable
final class PaneState {
    /// Slid away: the hub shows.
    private(set) var out = true
    /// The screen's width (where it rests when out).
    fileprivate(set) var width: CGFloat = 400
    /// The conversation's panels pane is open beside it (T-ex6p).
    private(set) var panelsOpen = false

    func show() {
        withAnimation(slide) { out = false }
    }

    func slideAway() {
        withAnimation(slide) {
            out = true
            panelsOpen = false
        }
    }

    /// Out with no animation (nothing to slide: the foreground went).
    func reset() {
        out = true
        panelsOpen = false
    }

    func setPanels(_ open: Bool) {
        guard open != panelsOpen else { return }
        withAnimation(slide) { panelsOpen = open }
    }

    var offset: CGFloat { out ? width : 0 }
    /// Wide enough for the panels to sit beside the conversation.
    var docksPanels: Bool { width >= wideMinWidth }
    /// The panels pane's width: the drawer's, beside a 52 point strip of
    /// the conversation; docked, 44% of the screen within 300 to 420.
    var panelsWidth: CGFloat {
        docksPanels ? min(max(width * 0.44, 300), 420) : min(max(width - 52, 0), 440)
    }
}

/// How far a swipe right on the hub has pulled the Projects drawer out, so
/// it follows the finger. Its own object so a pull redraws only the drawer
/// (`ProjectsOverlay`), not the screens.
@MainActor
@Observable
final class ProjectsPull {
    /// Points pulled out, from 0 to [width].
    fileprivate(set) var dx: CGFloat = 0
    /// The drawer's width: how far it can be pulled.
    fileprivate(set) var width: CGFloat = 360
    /// The drag's first move was across (it pulls), or not (the hub's list
    /// scrolls); nil until it moves.
    @ObservationIgnored fileprivate var horizontal: Bool?
    /// When the last pull let go (or was cancelled).
    @ObservationIgnored fileprivate var endedAt = Date.distantPast

    /// A tap on a hub row that is really the end of a pull: the row's button
    /// fires when the finger lifts inside it, however far it went across.
    var swallowsTap: Bool { horizontal == true || Date().timeIntervalSince(endedAt) < 0.35 }

    static func drawerWidth(screen: CGFloat) -> CGFloat { min(max(screen - 52, 0), 360) }

    /// How far out: 0 shut, 1 open.
    var fraction: CGFloat { width > 0 ? min(max(dx / width, 0), 1) : 0 }
}

/// Whether the open conversation has panels, whether they show, and how to
/// show or hide them: for the conversation's top bar button.
struct PanelsToggle {
    var available = false
    var open = false
    var toggle: () -> Void = {}
}

private struct PanelsToggleKey: EnvironmentKey {
    static let defaultValue = PanelsToggle()
}

extension EnvironmentValues {
    var panelsToggle: PanelsToggle {
        get { self[PanelsToggleKey.self] }
        set { self[PanelsToggleKey.self] = newValue }
    }
}

private let slide = Animation.spring(response: 0.32, dampingFraction: 0.9)

/// The project hub under everything, the open conversation (or new thread)
/// sliding over it, and the drawer (Macs, threads needing input, projects)
/// over both. Settings and pairing another Mac come up as sheets.
///
/// Dragging the conversation right, from anywhere on it, slides it away to
/// the hub, following the finger; it stays open there, and its row in the
/// hub brings it back. Swiping right on the hub opens the drawer; tapping
/// beside the drawer or swiping it left closes it.
struct PairedNav: View {
    let hub: Hub
    let tabPrefs: ProjectTabPrefs

    @State private var openProject: OpenProject?
    @State private var foreground: Foreground?
    /// The foreground's project, found when it opened: the body doesn't read
    /// the Mac's threads, which change all through a turn.
    @State private var foregroundProject: String?
    /// An app-wide panel (or a link's) full screen, in the hub's place.
    @State private var appPanel: OpenAppPanel?

    @State private var showProjects = false
    /// A notice opened the drawer only because this computer's projects hadn't
    /// come yet: it closes once `ensureProject` opens one of that computer's.
    @State private var closeDrawerWhenFilledFor: String?
    @State private var projectsPull = ProjectsPull()
    /// A swipe on the hub is under way: resets on its own when the system
    /// cancels it, which `onEnded` never hears about.
    @GestureState private var pullingProjects = false
    @State private var sheet: Sheet?
    @State private var pane = PaneState()
    /// The hub tab picked last (Threads or a panel), carried to the next project.
    @State private var hubTab: String?
    @State private var started = false
    /// The pairing count when Add Mac opened: once past it, that sheet closes.
    @State private var pairedSeqAtAdd = 0

    var body: some View {
        let fgMachine = foreground.flatMap { hub.machine($0.hostId) }
        GeometryReader { geometry in
            ZStack(alignment: .leading) {
                if let open = appPanel, let machine = hub.machine(open.hostId) {
                    AppPanelScreen(
                        machine: machine, open: open, showMacName: hub.machines.count > 1,
                        onOpenDrawer: { showProjects = true }, onClose: { appPanel = nil }
                    )
                    .id("\(machine.instanceId):\(open.show):\(open.link ?? "")")
                    .simultaneousGesture(openDrawerSwipe)
                    .accessibilityHidden(showProjects)
                } else {
                    hubLayer
                        .accessibilityHidden(showProjects || (!pane.out && fgMachine != nil))
                    if let foreground, let fgMachine {
                        ForegroundLayer(
                            machine: fgMachine, foreground: foreground, project: foregroundProject, pane: pane,
                            onStarted: { threadId in
                                self.foreground = .thread(hostId: fgMachine.hostId, threadId: threadId)
                            },
                            onRestored: { threadId in
                                // Restored after the user went back: nothing to turn live on screen.
                                guard self.foreground == foreground else { return }
                                if pane.out {
                                    self.foreground = nil
                                } else {
                                    self.foreground = .thread(hostId: fgMachine.hostId, threadId: threadId)
                                }
                            },
                            onGone: { closeForeground(foreground) })
                        // A Mac paired again, or another thread: a new screen.
                        .id("\(fgMachine.instanceId):\(String(describing: foreground))")
                        .modifier(
                            SlidingForeground(
                                pane: pane, canOpenPanels: hasThreadPanels(fgMachine, foreground)))
                        .accessibilityHidden(showProjects || pane.out)
                    }
                }
                ProjectsOverlay(visible: showProjects, pull: projectsPull, width: geometry.size.width) {
                    MachinesDrawer(
                        hub: hub,
                        currentProject: appPanel == nil ? openProject : nil,
                        currentPanel: appPanel,
                        onOpenProject: showProject,
                        onOpenPanel: showPanel,
                        onOpenThread: { hostId, threadId, project in
                            showThread(hostId: hostId, threadId: threadId, project: project)
                        },
                        onAddMac: {
                            pairedSeqAtAdd = hub.pairedSeq
                            sheet = .addMac
                        },
                        onOpenSettings: { sheet = .settings })
                } onDismiss: {
                    showProjects = false
                }
            }
            .onChange(of: pullingProjects) { _, pulling in
                // Cancelled mid-pull: slide back.
                guard !pulling else { return }
                if projectsPull.horizontal == true { projectsPull.endedAt = Date() }
                projectsPull.horizontal = nil
                if projectsPull.dx > 0 { withAnimation(slide) { projectsPull.dx = 0 } }
            }
            .onAppear {
                pane.width = geometry.size.width
                projectsPull.width = ProjectsPull.drawerWidth(screen: geometry.size.width)
            }
            .onChange(of: geometry.size.width) { _, width in
                pane.width = width
                projectsPull.width = ProjectsPull.drawerWidth(screen: width)
            }
        }
        // Swiped away while pairing: that pairing goes too.
        .sheet(item: $sheet, onDismiss: hub.cancelPairing) { sheet in
            switch sheet {
            case .settings:
                SettingsView(hub: hub)
            case .addMac:
                AddMacView(hub: hub) {
                    hub.cancelPairing()
                    self.sheet = nil
                }
            }
        }
        .onAppear(perform: restore)
        // A plugin view's tap opened a conversation or a link's panel, or a
        // notification was tapped (maybe before this screen was there).
        .onChange(of: hub.openRequest, initial: true) { _, request in
            guard let request else { return }
            hub.openRequest = nil
            switch request {
            case .thread(let hostId, let threadId):
                // A notification of a Mac since unpaired: nothing to show.
                guard let machine = hub.machine(hostId) else { return }
                // On a cold launch this may come before `onAppear`'s
                // restore: restore first (it runs once), so the last
                // project is under the thread and doesn't replace it after.
                restore()
                // Over Settings or Add Mac too: the thread is what was asked for.
                sheet = nil
                let project = resolveProjectForThread(machine.threads[threadId], machine.projects)
                showThread(hostId: hostId, threadId: threadId, project: project)
            case .computer(let hostId):
                guard hub.machine(hostId) != nil else { return }
                restore()
                sheet = nil
                appPanel = nil
                // Its last project (else its first) in place of what was open (#591).
                foreground = nil
                pane.reset()
                hub.select(hostId)
                if let path = defaultProject(hostId) {
                    setProject(OpenProject(hostId: hostId, path: path))
                    showProjects = false
                } else {
                    // Its projects haven't come yet: `ensureProject` opens one and closes this.
                    openProject = nil
                    showProjects = true
                    closeDrawerWhenFilledFor = hostId
                }
            case .link(let hostId, let link, let url):
                openLink(hostId: hostId, link: link, url: url)
            }
        }
        // The conversation on screen gets no notifications of its own.
        .onChange(of: onScreenThread, initial: true) { _, shown in
            hub.setOnScreenThread(hostId: shown?.hostId, threadId: shown?.threadId)
        }
        .onDisappear { hub.setOnScreenThread(hostId: nil, threadId: nil) }
        // Only the panels on screen keep their views mounted on the Mac.
        .onChange(of: panelScopes, initial: true) { _, scopes in
            PanelHosts.shared.retain { _, key in scopes.contains(key) || key.contains(":debug:") }
        }

        // Paired another Mac: back to the drawer, showing it.
        .onChange(of: hub.pairedSeq) { _, seq in
            if sheet == .addMac && seq > pairedSeqAtAdd {
                sheet = nil
                showProjects = true
            }
        }
        // A Mac unpaired: its hub and screens go with it.
        .onChange(of: hub.machines.map(\.hostId)) { _, ids in
            let paired = Set(ids)
            if let open = openProject, !paired.contains(open.hostId) {
                openProject = nil
                ensureProject()
                if openProject == nil { showProjects = true }
            }
            if let foreground, !paired.contains(foreground.hostId) {
                self.foreground = nil
                pane.reset()
            }
            if let open = appPanel, !paired.contains(open.hostId) {
                appPanel = nil
                showProjects = true
            }
            tabPrefs.retainHosts(paired)
            // A Mac paired again may keep drafts again; an unpaired one's go.
            if !paired.isEmpty { DraftStore.shared.retainHosts(paired) }
        }
        // There's always a project open (#591): the projects come after a
        // start, or a computer is chosen with none open yet.
        .onChange(of: projectFillKey) { _, _ in ensureProject() }
        // What a Mac says that belongs to no screen, over whichever shows.
        .overlay(alignment: .top) { MachineNotices(hub: hub) }
    }

    /// The conversation showing: slid in, with no app panel in its place.
    private var onScreenThread: OpenThreadKey? {
        guard appPanel == nil, !pane.out, case .thread(let hostId, let threadId) = foreground else { return nil }
        return OpenThreadKey(hostId: hostId, threadId: threadId)
    }

    /// The project a computer opens on: its last one while it's still listed
    /// (or before the list has come), else its first.
    private func defaultProject(_ hostId: String) -> String? {
        Hal.defaultProject(
            last: tabPrefs.lastProject(hostId: hostId), paths: hub.machine(hostId)?.projects.map(\.path) ?? [])
    }

    /// What `ensureProject` follows: the chosen Mac, its projects and the open one.
    private var projectFillKey: [String] {
        let paths = hub.active.flatMap { hub.machine($0) }?.projects.map(\.path) ?? []
        return [hub.active ?? "", openProject?.hostId ?? "", openProject?.path ?? ""] + paths
    }

    /// With no project open (or its Mac gone), the chosen Mac's opens under
    /// what shows. Only a Mac with no projects at all leaves the hub empty.
    private func ensureProject() {
        guard started else { return }
        // Another computer picked since the notice: its drawer stays.
        if closeDrawerWhenFilledFor != hub.active { closeDrawerWhenFilledFor = nil }
        if let open = openProject, hub.machine(open.hostId) != nil { return }
        guard let host = hub.active, let path = defaultProject(host) else { return }
        let close = closeDrawerWhenFilledFor == host
        setProject(OpenProject(hostId: host, path: path))
        if close { showProjects = false }
    }

    /// The project last opened on the chosen Mac, else the drawer, open (with
    /// `ensureProject`'s under it once the projects come).
    private func restore() {
        guard !started else { return }
        started = true
        if let host = hub.active, let path = tabPrefs.lastProject(hostId: host) {
            openProject = OpenProject(hostId: host, path: path)
        } else {
            showProjects = true
            ensureProject()
        }
    }

    @ViewBuilder private var hubLayer: some View {
        if let open = openProject, let machine = hub.machine(open.hostId) {
            ProjectHubScreen(
                machine: machine,
                project: open.path,
                showMacName: hub.machines.count > 1,
                tabPrefs: tabPrefs,
                activeThreadId: {
                    if case .thread(let host, let thread) = foreground, host == machine.hostId { thread } else { nil }
                }(),
                carriedTab: hubTab,
                onTabPicked: { hubTab = $0 },
                onOpenDrawer: { showProjects = true },
                onOpenThread: { thread in
                    guard !projectsPull.swallowsTap else { return }
                    showThread(hostId: machine.hostId, threadId: thread, project: open.path)
                },
                onNewThread: {
                    guard !projectsPull.swallowsTap else { return }
                    openForeground(
                        .newThread(hostId: machine.hostId, project: open.path, draftId: UUID()), project: open.path)
                },
                onProjectGone: {
                    tabPrefs.setLastProject(hostId: open.hostId, project: nil)
                    openProject = nil
                    // The next project (#591); the drawer only with none left.
                    ensureProject()
                    if openProject == nil && foreground == nil { showProjects = true }
                },
                onOpenDraft: { id in
                    guard !projectsPull.swallowsTap, let draftId = UUID(uuidString: id) else { return }
                    openForeground(
                        .newThread(hostId: machine.hostId, project: open.path, draftId: draftId), project: open.path)
                },
                onOpenArchived: { thread in
                    guard !projectsPull.swallowsTap, let gen = thread.archiveGen else { return }
                    openForeground(
                        .archived(
                            OpenArchivedThread(
                                hostId: machine.hostId, threadId: thread.id, archiveGen: gen, title: thread.title,
                                archivedAt: thread.archivedAt, project: open.path)),
                        project: open.path)
                },
                onThreadArchived: { thread in
                    // Archived from its row while its conversation is open: that goes too.
                    if foreground == .thread(hostId: machine.hostId, threadId: thread) {
                        foreground = nil
                        pane.reset()
                    }
                }
            )
            // Another project or Mac (or the Mac paired again): a new hub.
            .id("\(machine.instanceId):\(open.path)")
            .simultaneousGesture(openDrawerSwipe)
        } else {
            NoProjectPane { showProjects = true }
                .simultaneousGesture(openDrawerSwipe)
        }
    }

    /// A swipe right on the hub pulls the drawer out under the finger, as a
    /// swipe right on the conversation shows the hub. Let go past halfway,
    /// or flung right, it opens; else it slides back.
    private var openDrawerSwipe: some Gesture {
        DragGesture(minimumDistance: 16)
            .updating($pullingProjects) { _, state, _ in state = true }
            .onChanged { value in
                let pull = projectsPull
                if pull.horizontal == nil {
                    pull.horizontal = value.translation.width > abs(value.translation.height) * 1.2
                }
                guard pull.horizontal == true, !showProjects else { return }
                pull.dx = min(max(value.translation.width, 0), pull.width)
            }
            .onEnded { value in
                let pull = projectsPull
                let across = pull.horizontal == true
                pull.horizontal = nil
                if across { pull.endedAt = Date() }
                guard across, !showProjects else { return }
                let open = pull.dx > pull.width / 2 || value.velocity.width > 400
                withAnimation(slide) {
                    if open { showProjects = true }
                    pull.dx = 0
                }
            }
    }

    /// The panel hosts the screens show now (`PanelHosts` keys), so the
    /// others' views are unmounted.
    private var panelScopes: Set<String> {
        var keys = Set<String>()
        if let open = openProject, let machine = hub.machine(open.hostId) {
            keys.insert("\(machine.instanceId):project:\(open.path)")
        }
        if case .thread(let hostId, _) = foreground, let machine = hub.machine(hostId), let project = foregroundProject {
            keys.insert("\(machine.instanceId):thread-pane:\(project)")
        }
        if let open = appPanel, let machine = hub.machine(open.hostId) {
            keys.insert("\(machine.instanceId):app:\(open.show):\(open.project ?? ""):\(open.link ?? "")")
        }
        return keys
    }

    private func hasThreadPanels(_ machine: Machine, _ foreground: Foreground) -> Bool {
        guard case .thread = foreground, let project = foregroundProject else { return false }
        return !machine.threadPanels(project).isEmpty
    }

    /// A web link's panel, with the project on screen when it serves it,
    /// else the first it serves (Android's `linkPanelProject`); none: the browser.
    private func openLink(hostId: String, link: LinkPanel, url: String) {
        guard let machine = hub.machine(hostId) else { return }
        let here = openProject?.hostId == hostId ? openProject?.path : nil
        let project = linkPanelProject(link.panel, here: here, projects: machine.projects.map(\.path))
        if link.panel.scope == .project && project == nil {
            if let web = URL(string: url), ["http", "https"].contains(web.scheme?.lowercased()) {
                UIApplication.shared.open(web)
            }
            return
        }
        showPanel(
            OpenAppPanel(
                hostId: hostId, show: link.panel.show, title: link.panel.title, props: link.props, project: project,
                link: url))
    }

    /// Picked in the drawer: an app-wide panel, full screen.
    private func showPanel(_ open: OpenAppPanel) {
        showProjects = false
        hub.select(open.hostId)
        appPanel = open
    }

    // Picked in the drawer: another project's hub, full screen.
    private func showProject(_ project: OpenProject) {
        showProjects = false
        appPanel = nil
        hub.select(project.hostId)
        guard openProject != project else { return }
        setProject(project)
        foreground = nil
        pane.reset()
    }

    private func setProject(_ project: OpenProject) {
        closeDrawerWhenFilledFor = nil
        openProject = project
        tabPrefs.setLastProject(hostId: project.hostId, project: project.path)
    }

    /// A thread over its project's hub.
    private func showThread(hostId: String, threadId: String, project: String?) {
        hub.select(hostId)
        if let project { setProject(OpenProject(hostId: hostId, path: project)) }
        let machine = hub.machine(hostId)
        let resolved = project ?? resolveProjectForThread(machine?.threads[threadId], machine?.projects ?? [])
        openForeground(.thread(hostId: hostId, threadId: threadId), project: resolved)
    }

    /// The foreground's thread went (archived, or deleted from the archive):
    /// slide it away, then let go of it, unless another took its place.
    private func closeForeground(_ gone: Foreground) {
        pane.slideAway()
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(400))
            if foreground == gone && pane.out { foreground = nil }
        }
    }

    private func openForeground(_ next: Foreground, project: String?) {
        showProjects = false
        appPanel = nil
        foregroundProject = project
        if foreground != next {
            // A new screen comes in from the right edge.
            pane.reset()
            foreground = next
        }
        // After the new screen is laid out at the edge, so it slides in.
        Task { @MainActor in pane.show() }
    }
}

/// The open conversation (with its panels pane, when its project has
/// conversation panels) or new thread.
private struct ForegroundLayer: View {
    let machine: Machine
    let foreground: Foreground
    /// Its project, as found when it opened.
    let project: String?
    let pane: PaneState
    let onStarted: (String) -> Void
    let onRestored: (String) -> Void
    let onGone: () -> Void

    var body: some View {
        let screen = ForegroundScreen(
            machine: machine, foreground: foreground, onBack: pane.slideAway, onStarted: onStarted,
            onRestored: onRestored, onGone: onGone)
        if case .thread(_, let threadId) = foreground, let project,
            case let panels = machine.threadPanels(project), !panels.isEmpty
        {
            let host = PanelHosts.shared.host(machine, scope: "thread-pane:\(project)", project: project)
            let name = machine.projects.first { $0.path == project }?.name ?? ""
            ThreadPanelsLayout(pane: pane) {
                screen.environment(
                    \.panelsToggle,
                    PanelsToggle(available: true, open: pane.panelsOpen) { pane.setPanels(!pane.panelsOpen) })
            } panels: {
                PanelsPane(
                    machine: machine, host: host, projectName: name, thread: threadId, panels: panels,
                    onClose: { pane.setPanels(false) })
            }
        } else {
            screen
        }
    }
}

/// The conversation and its panels: docked beside it on a wide screen,
/// else sliding in from the right over it, a scrim over the strip left of
/// the conversation. A tap on the scrim, or a swipe right on the pane,
/// closes them.
private struct ThreadPanelsLayout<Screen: View, Panels: View>: View {
    let pane: PaneState
    @ViewBuilder let screen: () -> Screen
    @ViewBuilder let panels: () -> Panels
    @GestureState private var dragged: CGFloat = 0

    var body: some View {
        let width = pane.panelsWidth
        if pane.docksPanels {
            HStack(spacing: 0) {
                screen()
                if pane.panelsOpen {
                    Rectangle().fill(HalColors.border).frame(width: 1)
                    panels()
                        .frame(width: width)
                        .transition(.move(edge: .trailing))
                }
            }
        } else {
            ZStack(alignment: .trailing) {
                screen()
                    .accessibilityHidden(pane.panelsOpen)
                if pane.panelsOpen {
                    Color.black.opacity(0.45)
                        .ignoresSafeArea()
                        .contentShape(Rectangle())
                        .onTapGesture { pane.setPanels(false) }
                        .accessibilityElement()
                        .accessibilityLabel(PluginStrings.closePanels)
                        .accessibilityAddTraits(.isButton)
                        .accessibilityAction { pane.setPanels(false) }
                        .accessibilityIdentifier("panels.scrim")
                        .transition(.opacity)
                    panels()
                        .frame(width: width)
                        .compositingGroup()
                        .shadow(color: .black.opacity(0.3), radius: 16)
                        .offset(x: max(0, dragged))
                        .simultaneousGesture(closeSwipe)
                        .transition(.move(edge: .trailing))
                        .accessibilityAddTraits(.isModal)
                }
            }
        }
    }

    /// A swipe right on the pane closes it; vertical drags are its own.
    private var closeSwipe: some Gesture {
        DragGesture(minimumDistance: 16)
            .updating($dragged) { drag, state, _ in
                if drag.translation.width > abs(drag.translation.height) * 1.2 { state = drag.translation.width }
            }
            .onEnded { drag in
                let dx = drag.translation.width
                guard dx > abs(drag.translation.height) * 1.2 else { return }
                if dx > 72 || drag.predictedEndTranslation.width > 200 { pane.setPanels(false) }
            }
    }
}

/// The open conversation or new thread. Stage 3's screens go here.
private struct ForegroundScreen: View {
    let machine: Machine
    let foreground: Foreground
    let onBack: () -> Void
    let onStarted: (String) -> Void
    /// An archived thread restored: the live conversation takes its place.
    let onRestored: (String) -> Void
    /// Its thread went (archived, or deleted from the archive).
    let onGone: () -> Void

    var body: some View {
        switch foreground {
        case .thread(_, let threadId):
            ThreadScreen(machine: machine, threadId: threadId, onBack: onBack, onArchived: onGone)
        case .archived(let open):
            // Restored: the live conversation takes its place.
            ArchivedThreadScreen(
                machine: machine, threadId: open.threadId, archiveGen: open.archiveGen, title: open.title,
                archivedAt: open.archivedAt, onBack: onBack, onRestored: { onRestored(open.threadId) },
                onDeleted: onGone)
        case .newThread(_, let project, let draftId):
            NewThreadScreen(
                machine: machine, project: project, draftId: draftId, onBack: onBack, onStarted: onStarted)
        }
    }
}

/// Puts the foreground where `pane` says, and lets a drag right from
/// anywhere on it slide it away, and a drag left open its panels (when it
/// has some). Only this redraws while it moves. The drag's direction is
/// decided on its first move and kept in gesture state, so a drag the
/// system cancels leaves nothing behind.
private struct SlidingForeground: ViewModifier {
    let pane: PaneState
    let canOpenPanels: Bool

    private enum Direction { case right, left, other }
    private struct Drag: Equatable {
        var direction: Direction?
        var dx: CGFloat = 0
    }

    @GestureState(resetTransaction: Transaction(animation: slide)) private var drag = Drag()
    /// The direction its first move decided, for `onEnded` (gesture state
    /// is reset by then). Cleared when the drag ends or is cancelled.
    @State private var decided: Direction?

    func body(content: Content) -> some View {
        let follow = drag.direction == .right && !pane.panelsOpen ? max(0, drag.dx) : 0
        content
            .background(HalCanvas())
            .compositingGroup()
            .shadow(color: .black.opacity(pane.out && follow == 0 ? 0 : 0.25), radius: 10)
            .offset(x: pane.offset + follow)
            .allowsHitTesting(!pane.out)
            .simultaneousGesture(
                DragGesture(minimumDistance: 12, coordinateSpace: .global)
                    .updating($drag) { value, state, _ in
                        guard !pane.out else { return }
                        if state.direction == nil { state.direction = Self.direction(value.translation) }
                        state.dx = value.translation.width
                    }
                    .onChanged { value in
                        if decided == nil { decided = Self.direction(value.translation) }
                    }
                    .onEnded { value in
                        let first = decided
                        decided = nil
                        guard !pane.out, !pane.panelsOpen || pane.docksPanels else { return }
                        let dx = value.translation.width
                        let predicted = value.predictedEndTranslation.width
                        switch first {
                        case .right where !pane.panelsOpen:
                            if predicted > pane.width / 2 || dx > pane.width / 2 { pane.slideAway() }
                        case .right:
                            if dx > 72 || predicted > 200 { pane.setPanels(false) }
                        case .left where canOpenPanels && !pane.panelsOpen:
                            if dx < -72 || predicted < -200 { pane.setPanels(true) }
                        default:
                            break
                        }
                    })
            // Cancelled by the system: no onEnded, but the gesture state resets.
            .onChange(of: drag.direction == nil) { _, ended in if ended { decided = nil } }
    }

    /// Mostly across, and which way.
    private static func direction(_ t: CGSize) -> Direction {
        guard abs(t.width) > abs(t.height) * 1.2 else { return .other }
        return t.width > 0 ? .right : .left
    }
}

/// The drawer sliding in from the left over everything, a scrim beside it.
/// A tap on the scrim, or a swipe left, closes it.
private struct ProjectsOverlay<Content: View>: View {
    let visible: Bool
    let pull: ProjectsPull
    let width: CGFloat
    @ViewBuilder let content: () -> Content
    let onDismiss: () -> Void

    var body: some View {
        let drawerWidth = ProjectsPull.drawerWidth(screen: width)
        // Open, or as far as a swipe on the hub has pulled it.
        let fraction = visible ? 1 : pull.fraction
        // Kept while shut, off the leading edge, so a pull only moves it:
        // building it as the finger starts would stall the first frames.
        ZStack(alignment: .leading) {
            Color.black.opacity(0.45 * fraction)
                .ignoresSafeArea()
                .contentShape(Rectangle())
                .onTapGesture(perform: onDismiss)
                .allowsHitTesting(visible)
                .accessibilityElement()
                .accessibilityLabel(Strings.closeDrawer)
                .accessibilityAddTraits(.isButton)
                .accessibilityAction { onDismiss() }
                .accessibilityIdentifier("drawer.scrim")
                .accessibilityHidden(!visible)
            content()
                .frame(width: drawerWidth)
                .frame(maxHeight: .infinity)
                .compositingGroup()
                .shadow(color: .black.opacity(0.3 * fraction), radius: 16)
                .modifier(DrawerSwipe(onDismiss: onDismiss))
                .offset(x: visible ? 0 : pull.dx - drawerWidth - (pull.dx > 0 ? 0 : 32))
                .allowsHitTesting(visible)
                .accessibilityAddTraits(visible ? .isModal : [])
                .accessibilityHidden(!visible)
        }
        .animation(slide, value: visible)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
    }
}

/// Follows a swipe left on the drawer, and closes it when the swipe goes
/// far enough. Only this redraws while it moves, not the drawer. Vertical
/// drags are the drawer's list's: the swipe is decided on its first move,
/// in gesture state, so a cancelled drag leaves nothing behind.
private struct DrawerSwipe: ViewModifier {
    let onDismiss: () -> Void

    private struct Drag: Equatable {
        /// nil until the drag's first move; true when it's mostly across.
        var horizontal: Bool?
        var dx: CGFloat = 0
    }

    @GestureState private var drag = Drag()
    /// Whether its first move was across, for `onEnded`; cleared at the end
    /// or when the system cancels it (the gesture state resets).
    @State private var decided: Bool?

    func body(content: Content) -> some View {
        content
            .offset(x: drag.horizontal == true ? min(0, drag.dx) : 0)
            .simultaneousGesture(
                DragGesture(minimumDistance: 16)
                    .updating($drag) { value, state, _ in
                        if state.horizontal == nil {
                            state.horizontal = abs(value.translation.width) > abs(value.translation.height) * 1.2
                        }
                        state.dx = value.translation.width
                    }
                    .onChanged { value in
                        if decided == nil {
                            decided = abs(value.translation.width) > abs(value.translation.height) * 1.2
                        }
                    }
                    .onEnded { value in
                        let across = decided == true
                        decided = nil
                        guard across else { return }
                        if value.translation.width < -72 || value.predictedEndTranslation.width < -200 { onDismiss() }
                    })
            .onChange(of: drag.horizontal == nil) { _, ended in if ended { decided = nil } }
    }
}

/// The hub's place with no project chosen yet: a calm pointer to the drawer.
struct NoProjectPane: View {
    let onOpenDrawer: () -> Void

    var body: some View {
        NavigationStack {
            EmptyState(title: Strings.noProject, message: Strings.noProjectBody)
                .background(HalCanvas())
                .toolbar {
                    ToolbarItem(placement: .topBarLeading) {
                        Button(action: onOpenDrawer) {
                            Image(systemName: "line.3.horizontal")
                                .foregroundStyle(HalColors.textMuted)
                        }
                        .accessibilityLabel(Strings.openDrawer)
                        .accessibilityIdentifier("hub.drawer")
                    }
                }
        }
    }
}

/// Pairing another Mac, from the drawer.
private struct AddMacView: View {
    let hub: Hub
    let onClose: () -> Void

    var body: some View {
        NavigationStack {
            PairView(hub: hub)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button(Strings.cancel, action: onClose)
                            .accessibilityIdentifier("addMac.cancel")
                    }
                }
        }
        .interactiveDismissDisabled(hub.pairer != nil)
    }
}
