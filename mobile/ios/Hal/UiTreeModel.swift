import Foundation

// A view's tree as SwiftUI draws it. Each new tree from the Mac is a whole
// tree; building an `RTree` reuses the previous tree's node objects for
// every subtree that didn't change (same key, same node, same children),
// so a node view sees the very same object and SwiftUI skips its body:
// a new tree redraws only the nodes that changed and their ancestors.

/// A node and its children, resolved from indices. Immutable, so views
/// compare them by identity from anywhere.
final class RNode: Sendable {
    let node: UiNode
    /// Its children, overlays left out (they're drawn above the tree).
    let children: [RNode]
    /// Set for an overlay node: where it hangs. Its `children` are its content.
    let overlay: Overlay?
    /// The overlays among its children.
    let overlayChildren: [RNode]

    struct Overlay: Sendable {
        var anchor: UiOverlayAnchor
        /// The key of the node it hangs from.
        var anchorKey: String?
        var dismiss: String?
    }

    init(node: UiNode, children: [RNode], overlay: Overlay?, overlayChildren: [RNode]) {
        self.node = node
        self.children = children
        self.overlay = overlay
        self.overlayChildren = overlayChildren
    }

    var key: String { node.key }
}

final class RTree {
    let tree: UiTree
    let root: RNode?
    /// It scrolls itself (a `scroll_y`, a lazy list, a file, a split): give
    /// it the whole box; else it goes in a scroll view.
    let managesVerticalScroll: Bool
    /// The outermost vertical scrollers, which get room at their end.
    let outermostScrollers: Set<String>
    let byKey: [String: RNode]

    var view: UInt64 { tree.view }
    var rev: UInt64 { tree.rev }

    init(_ tree: UiTree, previous: RTree?) {
        self.tree = tree
        let nodes = tree.nodes
        var built = [RNode?](repeating: nil, count: nodes.count)
        var byKey: [String: RNode] = [:]
        var visiting = Set<Int>()
        let old = previous?.byKey ?? [:]

        func build(_ index: Int) -> RNode? {
            guard nodes.indices.contains(index) else { return nil }
            if let done = built[index] { return done }
            // Each node appears once; never loop on a bad tree.
            guard visiting.insert(index).inserted else { return nil }
            let node = nodes[index]
            var children: [RNode] = []
            var overlayChildren: [RNode] = []
            for child in node.children {
                guard let c = build(Int(child)) else { continue }
                if c.overlay == nil { children.append(c) } else { overlayChildren.append(c) }
            }
            var overlay: RNode.Overlay?
            if case .overlay(let anchor, let anchorNode, let dismiss) = node.kind {
                let anchorKey = anchorNode.flatMap { nodes.indices.contains(Int($0)) ? nodes[Int($0)].key : nil }
                overlay = RNode.Overlay(anchor: anchor, anchorKey: anchorKey, dismiss: dismiss)
                // An overlay's own content is all its children.
                children = node.children.compactMap { built[Int($0)] }
            }
            let r: RNode
            if let prev = old[node.key], Self.same(prev, node, children, overlayChildren) {
                r = prev
            } else {
                r = RNode(node: node, children: children, overlay: overlay, overlayChildren: overlayChildren)
            }
            built[index] = r
            byKey[node.key] = r
            return r
        }

        root = build(Int(tree.root))
        self.byKey = byKey

        managesVerticalScroll = nodes.contains { node in
            if node.style.scroll == .y { return true }
            switch node.kind {
            case .lazyList, .fileView, .split: return true
            default: return false
            }
        }
        var outermost: Set<String> = []
        func walk(_ node: RNode) {
            if node.overlay != nil { return }
            if Self.scrollsVertically(node.node) {
                outermost.insert(node.key)
                return
            }
            node.children.forEach(walk)
        }
        if let root { walk(root) }
        outermostScrollers = outermost
    }

    static func scrollsVertically(_ node: UiNode) -> Bool {
        if node.style.scroll == .y { return true }
        switch node.kind {
        case .lazyList, .fileView: return true
        default: return false
        }
    }

    /// The same node as before, down to its children's objects.
    private static func same(_ prev: RNode, _ node: UiNode, _ children: [RNode], _ overlays: [RNode]) -> Bool {
        guard prev.children.count == children.count, prev.overlayChildren.count == overlays.count,
            zip(prev.children, children).allSatisfy({ $0 === $1 }),
            zip(prev.overlayChildren, overlays).allSatisfy({ $0 === $1 })
        else { return false }
        let a = prev.node
        return a.kind == node.kind && a.style == node.style && a.onTap == node.onTap
            && a.onLongPress == node.onLongPress && a.tooltip == node.tooltip
    }

    /// The first vector scene drawn inline (not a pan-and-zoom one).
    var firstInlineScene: String? {
        tree.nodes.lazy.compactMap { node -> String? in
            guard !node.style.panZoom, case .vector(let key) = node.kind else { return nil }
            return key
        }.first
    }

    /// Whether a node's tap opens a scene full screen itself
    /// (`app:expand-vector:`), so no Expand row is needed.
    var hasExpandAction: Bool {
        tree.nodes.contains { $0.onTap.flatMap(AppAction.init) != nil }
    }

    /// The scene key of the vector named `name` (`<plugin>/<name>@<version>`).
    func sceneKey(named name: String) -> String? {
        tree.nodes.lazy.compactMap { node -> String? in
            guard case .vector(let key) = node.kind, sceneName(key) == name else { return nil }
            return key
        }.first
    }

    /// The first short line of text: a fence card's title, for the viewer.
    var headerTitle: String? {
        tree.nodes.lazy.compactMap { node -> String? in
            guard case .text(let content, _) = node.kind else { return nil }
            let t = content.trimmingCharacters(in: .whitespacesAndNewlines)
            return !t.isEmpty && t.count <= 64 && !t.contains("\n") ? t : nil
        }.first
    }

    /// The action of the panel's own Back (its list, from a detail view):
    /// a known name, else a control with an `arrow-left` icon.
    var backAction: String? {
        let known: Set<String> = ["back", "phone:back", "source:overview"]
        var fallback: String?
        var seen = Set<ObjectIdentifier>()
        func dfs(_ node: RNode) -> (arrow: Bool, known: String?) {
            guard seen.insert(ObjectIdentifier(node)).inserted else { return (false, nil) }
            if let tap = node.node.onTap, known.contains(tap) { return (true, tap) }
            var arrow: Bool = if case .icon("arrow-left") = node.node.kind { true } else { false }
            for child in node.children {
                let r = dfs(child)
                if let k = r.known { return (true, k) }
                if r.arrow { arrow = true }
            }
            if fallback == nil, arrow, let tap = node.node.onTap, !tap.hasPrefix("app:") { fallback = tap }
            return (arrow, nil)
        }
        guard let root else { return nil }
        return dfs(root).known ?? fallback
    }
}

/// An action the app handles itself (`app:`), never sent to the Mac.
enum AppAction: Equatable {
    /// Open the vector scene named this full screen.
    case expandVector(String)

    init?(_ action: String) {
        let prefix = "app:expand-vector:"
        guard action.hasPrefix(prefix), action.count > prefix.count else { return nil }
        self = .expandVector(String(action.dropFirst(prefix.count)))
    }

    static func isApp(_ action: String) -> Bool { action.hasPrefix("app:") }
}

/// `name` of a scene key `<plugin>/<name>@<version>`.
func sceneName(_ key: String) -> String? {
    guard let slash = key.firstIndex(of: "/"), let at = key.lastIndex(of: "@"), key.index(after: slash) < at else {
        return nil
    }
    return String(key[key.index(after: slash)..<at])
}
