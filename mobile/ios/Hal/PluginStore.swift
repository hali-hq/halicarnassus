import Observation
import SwiftUI

// One Mac's mounted plugin views, their scenes and the icons they draw
// (Android keeps these in `Machine.kt`). Each mounted view is an object of
// its own, so a new tree redraws only the screens showing that view, and
// each scene and icon sits in a box of its own, so a new scene redraws only
// the nodes drawing it.

/// Where a mounted view stands.
enum MountedViewState {
    case loading
    case ready(RTree)
    /// `waiting`: the Mac doesn't offer it for now (its plugins are still
    /// loading after a restart): keep it, the core mounts it again.
    case gone(reason: String, waiting: Bool)

    var tree: RTree? {
        if case .ready(let tree) = self { tree } else { nil }
    }
}

/// One mounted view of a plugin panel (or code block) on the Mac.
@MainActor
@Observable
final class MountedView {
    let handle: UInt64
    fileprivate(set) var state: MountedViewState = .loading
    /// Its lazy lists' rows that came, by list id, then row key.
    fileprivate(set) var rows: [String: [String: RTree]] = [:]
    /// What its ⋮ menu offers.
    fileprivate(set) var commands: [UiCommand] = []
    /// A tap needed something only the Mac can allow, until dismissed.
    var refused: CapabilityNotice?
    /// Goes up each time a terminal of it has new output, by process.
    fileprivate(set) var terminalTicks: [String: Int] = [:]
    /// Its text inputs' pending edits, sent before an action or command runs.
    @ObservationIgnored var inputFlushers: [String: () -> Void] = [:]

    init(handle: UInt64, commands: [UiCommand]) {
        self.handle = handle
        self.commands = commands
    }

    func flushInputs() {
        for flush in inputFlushers.values { flush() }
    }
}

/// A scene by key (or an icon by name), as it comes.
@MainActor
@Observable
final class SceneBox {
    fileprivate(set) var scene: UiScene?
}

@MainActor
final class PluginStore {
    private let client: HalClient
    private var views: [UInt64: MountedView] = [:]
    private var scenes: [String: SceneBox] = [:]
    /// Scene keys, the longest-arrived first.
    private var sceneOrder: [String] = []
    private var icons: [String: SceneBox] = [:]
    /// Which icon fetches are in flight, and which to ask again when they land.
    private var iconFetches = IconFetches()
    private var disposed = false
    /// Scenes kept before ones no tree names are dropped.
    private let maxScenes = 64

    /// Its Machine's `instanceId`: what's cached per Mac (pictures) is keyed by it.
    let instanceId: Int

    init(client: HalClient, instanceId: Int) {
        self.client = client
        self.instanceId = instanceId
    }

    func view(_ handle: UInt64) -> MountedView? { views[handle] }

    /// The scene named `key`: its box, to read in a view's body (the view
    /// redraws when the scene comes, and only then).
    func scene(_ key: String) -> SceneBox {
        if let box = scenes[key] { return box }
        let box = SceneBox()
        scenes[key] = box
        return box
    }

    /// An icon's scene box, fetched once while connected.
    func icon(_ name: String, connected: Bool) -> SceneBox {
        let box = icons[name] ?? SceneBox()
        icons[name] = box
        if box.scene == nil && connected { fetchIcon(name, into: box) }
        return box
    }

    /// Ask again for every plugin icon held (`<plugin id>/<name>`): the Mac
    /// answers what the plugin registers now (or the generic icon while it's
    /// still loading). The old scene stays until the answer.
    func refetchPluginIcons() {
        for (name, box) in icons where name.contains("/") { fetchIcon(name, into: box, refetch: true) }
    }

    /// The connection came back: no fetch is in flight any more.
    func reconnected() {
        iconFetches = IconFetches()
    }

    /// The plugin icons held, for tests.
    var pluginIconNames: [String] { icons.keys.filter { $0.contains("/") }.sorted() }

    private func fetchIcon(_ name: String, into box: SceneBox, refetch: Bool = false) {
        guard !disposed, iconFetches.start(name, refetch: refetch) else { return }
        let client = client
        Task { @MainActor [weak self] in
            let scene = await Task.detached { await client.icon(name: name) }.value
            guard let self, !self.disposed else { return }
            // None (the connection dropped): the old scene stays.
            if let scene { box.scene = scene }
            if self.iconFetches.finish(name) { self.fetchIcon(name, into: box) }
        }
    }

    func mountView(
        show: String, props: String, width: Float, height: Float, project: String? = nil, thread: String? = nil
    ) -> MountedView? {
        guard !disposed else { return nil }
        let handle = client.mountView(
            show: show, props: props, width: width, height: height, project: project, thread: thread)
        return track(handle)
    }

    func mountSlot(parent: UInt64, slot: String, show: String, props: String, width: Float, height: Float)
        -> MountedView?
    {
        guard !disposed else { return nil }
        let handle = client.mountSlot(parent: parent, slot: slot, show: show, props: props, width: width, height: height)
        return track(handle)
    }

    private func track(_ handle: UInt64) -> MountedView {
        let view = MountedView(handle: handle, commands: client.viewCommands(view: handle))
        views[handle] = view
        return view
    }

    func resize(_ view: UInt64, width: Float, height: Float) {
        guard !disposed else { return }
        client.resizeView(view: view, width: width, height: height)
    }

    func unmount(_ view: UInt64) {
        guard !disposed, views.removeValue(forKey: view) != nil else { return }
        client.unmountView(view: view)
    }

    func action(_ view: UInt64, _ action: String) {
        guard !disposed else { return }
        views[view]?.flushInputs()
        client.viewAction(view: view, action: action)
    }

    func input(_ view: UInt64, input: String, text: String, cursor: UInt32, event: InputEvent) {
        guard !disposed else { return }
        client.viewInput(view: view, input: input, text: text, cursor: cursor, event: event)
    }

    func listRows(_ view: UInt64, list: String, start: Int, count: Int) {
        guard !disposed, count > 0 else { return }
        client.listRows(view: view, list: list, start: UInt32(start), count: UInt32(count))
    }

    func runCommand(_ view: UInt64, _ command: String) {
        guard !disposed else { return }
        views[view]?.flushInputs()
        client.runViewCommand(view: view, command: command)
    }

    func terminalScreen(_ view: UInt64, process: String) async throws -> TerminalScreen {
        let client = client
        return try await Task.detached { try await client.terminalScreen(view: view, process: process) }.value
    }

    func fileLines(_ view: UInt64, file: UInt32, start: UInt64, count: UInt32) async throws -> FileLines {
        let client = client
        return try await Task.detached {
            try await client.fileLines(view: view, file: file, start: start, count: count)
        }.value
    }

    func image(_ ref: String) async throws -> ImageData {
        let client = client
        return try await Task.detached { try await client.image(image: ref, maxPx: nil) }.value
    }

    /// What `changes` brought for plugin views.
    func apply(_ changes: Changes) {
        guard !disposed else { return }
        for scene in changes.scenes {
            self.scene(scene.key).scene = scene
            sceneOrder.removeAll { $0 == scene.key }
            sceneOrder.append(scene.key)
        }
        for update in changes.views {
            switch update {
            case .tree(let tree):
                guard let view = views[tree.view] else { continue }
                view.state = .ready(RTree(tree, previous: view.state.tree))
                pruneRows(view, tree)
            case .gone(let handle, let reason, let waiting):
                guard let view = views[handle] else { continue }
                view.state = .gone(reason: reason, waiting: waiting)
                // The core forgets them, even while waiting.
                view.rows = [:]
                view.commands = []
                view.terminalTicks = [:]
                view.refused = nil
            }
        }
        for batch in changes.rows {
            guard let view = views[batch.view] else { continue }
            var list = view.rows[batch.list] ?? [:]
            for row in batch.rows {
                list[row.key] = RTree(UiTree(view: batch.view, rev: 0, root: row.root, nodes: row.nodes), previous: nil)
            }
            view.rows[batch.list] = list
        }
        for entry in changes.commands { views[entry.view]?.commands = entry.commands }
        for notice in changes.refused {
            if let handle = notice.view, let view = views[handle] { view.refused = notice }
        }
        for change in changes.terminals {
            guard let view = views[change.view] else { continue }
            view.terminalTicks[change.process, default: 0] += 1
        }
        if scenes.count > maxScenes { pruneScenes() }
    }

    /// Rows of lists no longer in the tree, or no longer listed, go.
    private func pruneRows(_ view: MountedView, _ tree: UiTree) {
        guard !view.rows.isEmpty else { return }
        var lists: [String: Set<String>] = [:]
        for node in tree.nodes {
            if case .lazyList(let id, let items, _) = node.kind { lists[id] = Set(items) }
        }
        var pruned: [String: [String: RTree]] = [:]
        for (id, rows) in view.rows {
            guard let keep = lists[id] else { continue }
            let kept = rows.filter { keep.contains($0.key) }
            if !kept.isEmpty { pruned[id] = kept }
        }
        if pruned.count != view.rows.count || pruned.values.map(\.count) != view.rows.values.map(\.count) {
            view.rows = pruned
        }
    }

    /// Drops the longest-arrived scenes no mounted view's tree names, down
    /// to `maxScenes`: the trees screens keep for later (a cached card)
    /// keep theirs as long as there's room.
    private func pruneScenes() {
        var named: Set<String> = []
        for view in views.values {
            for tree in [view.state.tree].compactMap({ $0 }) + view.rows.values.flatMap(\.values) {
                for node in tree.tree.nodes {
                    if case .vector(let key) = node.kind { named.insert(key) }
                }
            }
        }
        // Boxes asked for that no scene came to yet go too, unless named.
        for key in scenes.keys where scenes[key]?.scene == nil && !named.contains(key) { scenes[key] = nil }
        var over = scenes.count - maxScenes
        for key in sceneOrder where over > 0 && !named.contains(key) {
            scenes[key]?.scene = nil
            scenes[key] = nil
            over -= 1
        }
        sceneOrder.removeAll { scenes[$0] == nil }
    }

    /// The Mac went for good: every view with it.
    func dispose() {
        guard !disposed else { return }
        disposed = true
        for handle in views.keys { client.unmountView(view: handle) }
        views.removeAll()
        scenes.removeAll()
        icons.removeAll()
    }
}

/// Icon fetches in flight. A refetch of one still in flight is marked, and
/// asked again when it lands: its answer may be from before the change.
struct IconFetches {
    private var loading: Set<String> = []
    private var stale: Set<String> = []

    /// Whether to fetch `name` now.
    mutating func start(_ name: String, refetch: Bool) -> Bool {
        if loading.insert(name).inserted { return true }
        if refetch { stale.insert(name) }
        return false
    }

    /// A fetch of `name` landed: true when it should be asked again.
    mutating func finish(_ name: String) -> Bool {
        loading.remove(name)
        return stale.remove(name) != nil
    }
}
