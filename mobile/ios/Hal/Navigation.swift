import Observation
import SwiftUI

/// What slides over the Project Hub: a conversation, or a new thread being
/// drafted. Stage 3 fills in their screens (`ThreadScreen`, `NewThreadScreen`).
enum Foreground: Equatable {
    case thread(hostId: String, threadId: String)
    case newThread(hostId: String, project: String, draftId: UUID)

    var hostId: String {
        switch self {
        case .thread(let hostId, _), .newThread(let hostId, _, _): hostId
        }
    }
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
                ProgressView()
            case .unreadable(let locked):
                VStack(spacing: 16) {
                    Text(locked ? Strings.storeUnreadable : Strings.storeFailed)
                        .multilineTextAlignment(.center)
                        .accessibilityIdentifier("store.unreadable")
                    Button(Strings.tryAgain, action: hub.retryLoad)
                        .buttonStyle(.borderedProminent)
                        .accessibilityIdentifier("store.retry")
                    Button(Strings.forgetAndPair, role: .destructive, action: hub.forgetAll)
                        .accessibilityIdentifier("store.forget")
                }
                .padding(32)
            case .ready:
                if hub.machines.isEmpty {
                    PairView(hub: hub)
                } else {
                    PairedNav(hub: hub, tabPrefs: tabPrefs)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(HalColors.appBg)
        .tint(HalColors.accent)
    }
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
    /// How far a drag has moved it from where it rests, in points.
    fileprivate(set) var drag: CGFloat = 0
    /// The screen's width (where it rests when out).
    fileprivate(set) var width: CGFloat = 400

    func show() {
        withAnimation(slide) {
            out = false
            drag = 0
        }
    }

    func slideAway() {
        withAnimation(slide) {
            out = true
            drag = 0
        }
    }

    /// Out with no animation (nothing to slide: the foreground went).
    func reset() {
        out = true
        drag = 0
    }

    var offset: CGFloat { (out ? width : 0) + drag }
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
    @State private var showProjects = false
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
                hubLayer
                    .accessibilityHidden(showProjects || (!pane.out && fgMachine != nil))
                if let foreground, let fgMachine {
                    ForegroundScreen(
                        machine: fgMachine, foreground: foreground, onBack: pane.slideAway,
                        onStarted: { threadId in
                            self.foreground = .thread(hostId: fgMachine.hostId, threadId: threadId)
                        }
                    )
                    // A Mac paired again, or another thread: a new screen.
                    .id("\(fgMachine.instanceId):\(String(describing: foreground))")
                    .modifier(SlidingForeground(pane: pane))
                    .accessibilityHidden(showProjects || pane.out)
                }
                ProjectsOverlay(visible: showProjects, width: geometry.size.width) {
                    MachinesDrawer(
                        hub: hub,
                        currentProject: openProject,
                        onOpenProject: showProject,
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
            .onAppear { pane.width = geometry.size.width }
            .onChange(of: geometry.size.width) { _, width in pane.width = width }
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
                showProjects = true
            }
            if let foreground, !paired.contains(foreground.hostId) {
                self.foreground = nil
                pane.reset()
            }
            tabPrefs.retainHosts(paired)
        }
    }

    /// The project last opened on the chosen Mac, else the drawer, open.
    private func restore() {
        guard !started else { return }
        started = true
        if let host = hub.active, let path = tabPrefs.lastProject(hostId: host) {
            openProject = OpenProject(hostId: host, path: path)
        } else {
            showProjects = true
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
                    showThread(hostId: machine.hostId, threadId: thread, project: open.path)
                },
                onNewThread: {
                    openForeground(.newThread(hostId: machine.hostId, project: open.path, draftId: UUID()))
                },
                onProjectGone: {
                    tabPrefs.setLastProject(hostId: open.hostId, project: nil)
                    openProject = nil
                    if foreground == nil { showProjects = true }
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

    /// A swipe right on the hub opens the drawer, as a swipe right on the
    /// conversation shows the hub.
    private var openDrawerSwipe: some Gesture {
        DragGesture(minimumDistance: 24)
            .onEnded { drag in
                let dx = drag.translation.width
                if dx > 72 && dx > abs(drag.translation.height) * 2 { showProjects = true }
            }
    }

    // Picked in the drawer: another project's hub, full screen.
    private func showProject(_ project: OpenProject) {
        showProjects = false
        hub.select(project.hostId)
        guard openProject != project else { return }
        setProject(project)
        foreground = nil
        pane.reset()
    }

    private func setProject(_ project: OpenProject) {
        openProject = project
        tabPrefs.setLastProject(hostId: project.hostId, project: project.path)
    }

    /// A thread over its project's hub.
    private func showThread(hostId: String, threadId: String, project: String?) {
        hub.select(hostId)
        if let project { setProject(OpenProject(hostId: hostId, path: project)) }
        openForeground(.thread(hostId: hostId, threadId: threadId))
    }

    private func openForeground(_ next: Foreground) {
        showProjects = false
        if foreground != next {
            // A new screen comes in from the right edge.
            pane.reset()
            foreground = next
        }
        // After the new screen is laid out at the edge, so it slides in.
        Task { @MainActor in pane.show() }
    }
}

/// The open conversation or new thread. Stage 3's screens go here.
private struct ForegroundScreen: View {
    let machine: Machine
    let foreground: Foreground
    let onBack: () -> Void
    let onStarted: (String) -> Void

    var body: some View {
        switch foreground {
        case .thread(_, let threadId):
            ThreadScreen(machine: machine, threadId: threadId, onBack: onBack)
        case .newThread(_, let project, let draftId):
            NewThreadScreen(
                machine: machine, project: project, draftId: draftId, onBack: onBack, onStarted: onStarted)
        }
    }
}

/// Puts the foreground where `pane` says, and lets a drag right from
/// anywhere on it slide it away. Only this redraws while it moves.
private struct SlidingForeground: ViewModifier {
    let pane: PaneState
    /// The drag's direction, decided on its first move: nil until then,
    /// true when it's this pane's (rightwards, more across than down).
    @State private var horizontal: Bool?

    func body(content: Content) -> some View {
        content
            .background(HalColors.appBg)
            .compositingGroup()
            .shadow(color: .black.opacity(pane.out && pane.drag == 0 ? 0 : 0.25), radius: 10)
            .offset(x: pane.offset)
            .allowsHitTesting(!pane.out || pane.drag != 0)
            .simultaneousGesture(
                DragGesture(minimumDistance: 12, coordinateSpace: .global)
                    .onChanged { drag in
                        guard !pane.out else { return }
                        let dx = drag.translation.width
                        let dy = drag.translation.height
                        if horizontal == nil { horizontal = dx > 0 && abs(dx) > abs(dy) * 1.2 }
                        guard horizontal == true else { return }
                        pane.drag = max(0, dx)
                    }
                    .onEnded { drag in
                        defer { horizontal = nil }
                        guard horizontal == true, !pane.out else { return }
                        let far =
                            drag.predictedEndTranslation.width > pane.width / 2
                            || drag.translation.width > pane.width / 2
                        if far { pane.slideAway() } else { withAnimation(slide) { pane.drag = 0 } }
                    })
    }
}

/// The drawer sliding in from the left over everything, a scrim beside it.
/// A tap on the scrim, or a swipe left, closes it.
private struct ProjectsOverlay<Content: View>: View {
    let visible: Bool
    let width: CGFloat
    @ViewBuilder let content: () -> Content
    let onDismiss: () -> Void

    var body: some View {
        let drawerWidth = min(max(width - 52, 0), 360)
        ZStack(alignment: .leading) {
            if visible {
                Color.black.opacity(0.45)
                    .ignoresSafeArea()
                    .contentShape(Rectangle())
                    .onTapGesture(perform: onDismiss)
                    .accessibilityElement()
                    .accessibilityLabel(Strings.closeDrawer)
                    .accessibilityAddTraits(.isButton)
                    .accessibilityAction { onDismiss() }
                    .accessibilityIdentifier("drawer.scrim")
                    .transition(.opacity)
                content()
                    .frame(width: drawerWidth)
                    .frame(maxHeight: .infinity)
                    .background(HalColors.appBg.ignoresSafeArea())
                    .compositingGroup()
                    .shadow(color: .black.opacity(0.3), radius: 16)
                    .modifier(DrawerSwipe(onDismiss: onDismiss))
                    .transition(.move(edge: .leading))
                    .accessibilityAddTraits(.isModal)
            }
        }
        .animation(slide, value: visible)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
        .allowsHitTesting(visible)
    }
}

/// Follows a swipe left on the drawer, and closes it when the swipe goes
/// far enough. Only this redraws while it moves, not the drawer. Vertical
/// drags are the drawer's list's: the swipe is decided on its first move.
private struct DrawerSwipe: ViewModifier {
    let onDismiss: () -> Void
    @GestureState private var dragged: CGFloat = 0
    /// nil until the drag's first move; true when it's mostly across.
    @State private var horizontal: Bool?

    func body(content: Content) -> some View {
        content
            .offset(x: min(0, dragged))
            .simultaneousGesture(
                DragGesture(minimumDistance: 16)
                    .updating($dragged) { drag, state, _ in
                        if horizontal == true { state = drag.translation.width }
                    }
                    .onChanged { drag in
                        if horizontal == nil {
                            horizontal = abs(drag.translation.width) > abs(drag.translation.height) * 1.2
                        }
                    }
                    .onEnded { drag in
                        defer { horizontal = nil }
                        guard horizontal == true else { return }
                        if drag.translation.width < -72 || drag.predictedEndTranslation.width < -200 {
                            onDismiss()
                        }
                    })
    }
}

/// The hub's place with no project chosen yet: a calm pointer to the drawer.
struct NoProjectPane: View {
    let onOpenDrawer: () -> Void

    var body: some View {
        NavigationStack {
            EmptyState(title: Strings.noProject, message: Strings.noProjectBody)
                .background(HalColors.appBg)
                .toolbar {
                    ToolbarItem(placement: .topBarLeading) {
                        Button(action: onOpenDrawer) {
                            Image(systemName: "line.3.horizontal")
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
