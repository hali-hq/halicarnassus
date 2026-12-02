import Observation
import SwiftUI

// A plugin view's tree, drawn natively (Android's `PluginView.kt`): each
// node's style in box-model order (margin, opacity, shadow, size, clip,
// background, border, touch, scroll, padding), its kind, and its children
// in a flex box. Nodes are views of their own, keyed by the core's keys, and
// a node whose subtree didn't change is the same `RNode` as before, so a new
// tree redraws only what changed.

private let defaultTextSize: CGFloat = 14
private let defaultLineHeight: CGFloat = 1.4

/// What a node's state needs that isn't in the tree: one per node (by key)
/// that has any, so a tap's pending dim or a tooltip redraws that node only.
@MainActor
@Observable
final class NodeState {
    /// A tap went to the Mac and hasn't come back after a while.
    var dimmed = false
    var tooltip: String?
}

/// A drawn tree's context: the Mac, the view, and what its nodes share.
@MainActor
@Observable
final class TreeContext {
    @ObservationIgnored let machine: Machine
    @ObservationIgnored let store: PluginStore
    @ObservationIgnored let view: UInt64
    /// The tree's revision; text inputs read it to take the plugin's resets.
    private(set) var rev: UInt64 = 0
    /// Opens a vector scene full screen.
    @ObservationIgnored var onExpandVector: ((UiScene) -> Void)?
    /// The outermost vertical scrollers, and the room they get at their end.
    @ObservationIgnored var scrollEnd: (keys: Set<String>, padding: CGFloat) = ([], 0)
    @ObservationIgnored private var states: [String: NodeState] = [:]
    @ObservationIgnored private var pending: (key: String, rev: UInt64, at: Date)?
    @ObservationIgnored private var pendingTask: Task<Void, Never>?

    init(machine: Machine, store: PluginStore, view: UInt64) {
        self.machine = machine
        self.store = store
        self.view = view
    }

    func state(_ key: String) -> NodeState {
        if let s = states[key] { return s }
        let s = NodeState()
        states[key] = s
        return s
    }

    /// A new tree: a tap waiting on it has its answer.
    func treeChanged(_ tree: RTree) {
        guard tree.rev != rev else { return }
        rev = tree.rev
        if let p = pending, p.rev != rev { clearPending() }
        // Forget the state of nodes that went: a lazy list row's nodes
        // (`row:<list>:<row>/<node>`) while their row is listed.
        var rows: Set<Substring> = []
        for node in tree.tree.nodes {
            if case .lazyList(let id, let items, _) = node.kind {
                for key in uniqueKeys(items) { rows.insert("row:\(id):\(key)") }
            }
        }
        for key in states.keys where states[key]?.tooltip == nil {
            // List ids and row keys may hold "/" themselves (a list keyed by
            // path): the row is listed if any "/" ends a listed row's prefix.
            let live =
                key.hasPrefix("row:")
                ? key.indices.contains { key[$0] == "/" && rows.contains(key[..<$0]) }
                : tree.byKey[key] != nil
            if !live { states[key] = nil }
        }
    }

    /// A node's tap: haptics and the action, or what the app does itself.
    /// A second tap on the same node before the tree changes is dropped.
    func tap(_ key: String, _ action: String, sceneKey: (String) -> String?) {
        if let p = pending, p.key == key, p.rev == rev, Date().timeIntervalSince(p.at) < 0.25 { return }
        Haptics.click()
        if let app = AppAction(action) {
            if case .expandVector(let name) = app, let key = sceneKey(name),
                let scene = store.scene(key).scene
            {
                onExpandVector?(scene)
            }
            return
        }
        if AppAction.isApp(action) { return }
        clearPending()
        pending = (key, rev, Date())
        let state = state(key)
        let sentAt = rev
        // Dim it if the Mac takes a while (Tailscale, cellular), for 2 s at most.
        pendingTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(180))
            guard let self, !Task.isCancelled, self.rev == sentAt else { return }
            state.dimmed = true
            try? await Task.sleep(for: .seconds(2))
            guard !Task.isCancelled else { return }
            state.dimmed = false
        }
        store.action(view, action)
    }

    func longPress(_ key: String, _ action: String?, tooltip: String?) {
        if let action {
            Haptics.longPress()
            store.action(view, action)
        } else if let tooltip {
            Haptics.click()
            let state = state(key)
            state.tooltip = tooltip
            Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(2500))
                if state.tooltip == tooltip { state.tooltip = nil }
            }
        }
    }

    private func clearPending() {
        pendingTask?.cancel()
        pendingTask = nil
        if let p = pending { states[p.key]?.dimmed = false }
        pending = nil
    }

    /// A web page opens in the browser (or a Mac plugin's phone panel, as
    /// the Hub decides); anything else goes to the plugin.
    func hotspot(_ action: String) {
        let lower = action.lowercased()
        if lower.hasPrefix("http://") || lower.hasPrefix("https://"), let url = URL(string: action) {
            machine.openLink(url)
        } else {
            store.action(view, action)
        }
    }
}

/// How a node sits in its parent.
struct ParentInfo: Equatable {
    enum Direction: Equatable { case row, column, block }
    /// Nil: not in a flex box (an overlay, a list row, a split pane).
    var direction: Direction?
    var alignItems: FlexAlign = .start
    /// In a menu: full width unless sized.
    var inOverlay = false
    /// Prefix for its key, inside a lazy list's row.
    var scope = ""
    /// The parent scrolls vertically (a vertical scroller inside caps its height).
    var inVerticalScroll = false
}

/// A mounted view's tree, drawn. `fillHeight`: the box is the view's own
/// height (a panel that scrolls itself); else it's as tall as it draws.
struct PluginViewTree: View {
    let tree: RTree
    let machine: Machine
    var fillHeight = false
    /// Room below the outermost vertical scroller's content, to scroll clear
    /// of something floating over it.
    var scrollEndPadding: CGFloat = 0
    var onExpandVector: ((UiScene) -> Void)?

    var body: some View {
        // A remounted view (Retry) has a new handle: a new context with it.
        TreeHost(
            tree: tree, machine: machine, fillHeight: fillHeight, scrollEndPadding: scrollEndPadding,
            onExpandVector: onExpandVector
        )
        .id(tree.view)
    }
}

/// One view's trees, in the context they share across its trees.
private struct TreeHost: View {
    let tree: RTree
    let fillHeight: Bool
    let scrollEndPadding: CGFloat
    let onExpandVector: ((UiScene) -> Void)?
    @State private var ctx: TreeContext

    init(
        tree: RTree, machine: Machine, fillHeight: Bool, scrollEndPadding: CGFloat,
        onExpandVector: ((UiScene) -> Void)?
    ) {
        self.tree = tree
        self.fillHeight = fillHeight
        self.scrollEndPadding = scrollEndPadding
        self.onExpandVector = onExpandVector
        _ctx = State(initialValue: TreeContext(machine: machine, store: machine.plugins, view: tree.view))
    }

    var body: some View {
        // Not observed: nodes read these when they draw or are tapped.
        ctx.onExpandVector = onExpandVector
        ctx.scrollEnd = (scrollEndPadding > 0 ? tree.outermostScrollers : [], scrollEndPadding)
        return Group {
            if let root = tree.root {
                NodeView(node: root, ctx: ctx, parent: ParentInfo(direction: nil), fill: (true, fillHeight))
                    .equatable()
            }
        }
        .onChange(of: tree.rev, initial: true) { _, _ in ctx.treeChanged(tree) }
    }
}

/// One node and its subtree. Equal (and so not drawn again) while it's the
/// same node object in the same context and place.
struct NodeView: View, Equatable {
    let node: RNode
    let ctx: TreeContext
    let parent: ParentInfo
    /// Whether it takes the whole proposed width and height.
    let fill: (width: Bool, height: Bool)

    nonisolated static func == (a: NodeView, b: NodeView) -> Bool {
        a.node === b.node && a.ctx === b.ctx && a.parent == b.parent && a.fill == b.fill
    }

    private var key: String { parent.scope + node.key }

    var body: some View {
        let n = node.node
        kind
            .modifier(NodeChrome(node: n, ctx: ctx, key: key, parent: parent, fill: fill))
            .modifier(OverlayPresenter(overlay: node.overlayChildren.first, ctx: ctx, scope: parent.scope))
    }

    // MARK: Kinds

    @ViewBuilder private var kind: some View {
        let n = node.node
        let style = n.style
        switch n.kind {
        case .container:
            container
        case .text(let content, let selectable):
            if selectable {
                styledText(content, style.text).textSelection(.enabled)
            } else {
                styledText(content, style.text)
            }
        case .markdown(let blocks):
            PluginMarkdown(
                blocks: blocks, machine: ctx.machine, onAction: { ctx.store.action(ctx.view, $0) }, onLink: { ctx.machine.openLink($0) })
        case .icon(let name):
            IconNode(store: ctx.store, machine: ctx.machine, name: name, tint: Color(rgba: style.text.color))
        case .image(let image):
            PluginImage(store: ctx.store, ref: image, cover: style.objectCover)
        case .vector(let key):
            VectorNode(ctx: ctx, sceneKey: key, style: style)
        case .spinner:
            PulsingDot(size: 8, label: Strings.loading).frame(maxWidth: .infinity, maxHeight: .infinity)
        case .textInput(let id, let value, let placeholder, let maxLines, let multiline):
            PluginTextInput(
                ctx: ctx, id: id, value: value, placeholder: placeholder, maxLines: Int(maxLines),
                multiline: multiline, style: style)
        case .overlay:
            EmptyView()
        case .lazyList(let id, let items, let followTail):
            PluginLazyList(
                ctx: ctx, id: id, items: items, followTail: followTail,
                endPadding: ctx.scrollEnd.keys.contains(key) ? ctx.scrollEnd.padding : 0, scope: parent.scope)
        case .split(let id, let horizontal, let sizes, let titles):
            PluginSplit(ctx: ctx, id: id, horizontal: horizontal, sizes: sizes, titles: titles, panes: node.children)
        case .terminal(let process):
            // Another process under the same node: a fresh screen.
            PluginTerminal(ctx: ctx, process: process, style: style, bounded: !parent.inVerticalScroll)
                .id(process)
        case .fileView(let file, let lineNumbers):
            PluginFileView(
                ctx: ctx, file: file, lineNumbers: lineNumbers, style: style, bounded: !parent.inVerticalScroll,
                endPadding: ctx.scrollEnd.keys.contains(key) ? ctx.scrollEnd.padding : 0
            )
            // Another file under the same node: its own pages.
            .id(file)
        case .slot(let id, let show, let props, let fit):
            PluginSlotView(
                machine: ctx.machine, parentView: ctx.view, id: id, show: show, props: props,
                fit: fit || parent.inVerticalScroll, onExpandVector: ctx.onExpandVector)
        case .unsupported(let what):
            Text(PluginStrings.unsupported(what))
                .font(.caption2)
                .foregroundStyle(HalColors.textFaint)
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .background(HalColors.surfaceOpaque, in: RoundedRectangle(cornerRadius: HalRadii.item))
                .overlay(RoundedRectangle(cornerRadius: HalRadii.item).strokeBorder(HalColors.border))
        }
    }

    @ViewBuilder private var container: some View {
        let style = node.node.style
        let row = style.direction == .row
        let direction: ParentInfo.Direction = row ? .row : style.direction == .column ? .column : .block
        let defaultAlign: FlexAlign = style.direction == .none ? .start : .stretch
        let align = style.alignItems.map(FlexAlign.init) ?? defaultAlign
        let childParent = ParentInfo(
            direction: style.wrap ? nil : direction, alignItems: align, inOverlay: false, scope: parent.scope,
            inVerticalScroll: parent.inVerticalScroll || style.scroll == .y)
        UiFlexLayout(
            row: row, gap: CGFloat(max(style.gap, 0)), alignItems: align,
            justify: style.justify.map(FlexJustify.init) ?? .start, wrap: style.wrap,
            fillWidth: fill.width, fillHeight: fill.height
        ) {
            ForEach(node.children, id: \.key) { child in
                NodeView(
                    node: child, ctx: ctx, parent: childParent,
                    fill: Self.childFill(child.node.style, parent: childParent)
                )
                .equatable()
                .layoutValue(key: FlexChildKey.self, value: Self.flexData(child.node))
            }
        }
    }

    /// Whether a child takes its whole box on each axis: a fraction of it,
    /// a stretched cross axis, or a growing main one.
    static func childFill(_ style: UiStyle, parent: ParentInfo) -> (width: Bool, height: Bool) {
        let autoW = style.width == nil || style.width == .auto
        let autoH = style.height == nil || style.height == .auto
        var w = if case .fraction = style.width { true } else { false }
        var h = if case .fraction = style.height { true } else { false }
        let stretch = (style.alignSelf.map(FlexAlign.init) ?? parent.alignItems) == .stretch
        switch parent.direction {
        case .row:
            w = w || style.grow > 0
            h = h || (stretch && autoH)
        case .column, .block:
            h = h || style.grow > 0
            w = w || (stretch && autoW)
        case nil:
            w = w || (parent.inOverlay && style.width == nil)
        }
        return (w, h)
    }

    static func flexData(_ node: UiNode) -> FlexChildData {
        let style = node.style
        var data = FlexChildData(
            grow: CGFloat(style.grow), shrink: CGFloat(style.shrink), alignSelf: style.alignSelf.map(FlexAlign.init))
        if style.position == .absolute {
            data.absolute = FlexInsets(
                top: style.top.map { CGFloat($0) }, right: style.right.map { CGFloat($0) },
                bottom: style.bottom.map { CGFloat($0) }, left: style.left.map { CGFloat($0) })
        }
        data.clips = style.overflowHidden || style.scroll != .none
        switch node.kind {
        case .lazyList, .fileView, .split, .terminal, .slot: data.clips = true
        default: break
        }
        if case .fraction(let f) = style.width { data.widthFraction = CGFloat(f) }
        if case .fraction(let f) = style.height { data.heightFraction = CGFloat(f) }
        return data
    }
}

/// Text in a node's inherited style.
func styledText(_ content: String, _ t: UiText) -> some View {
    StyledText(content: content, t: t)
}

/// Text in a node's style, at its size scaled by the text size (Settings'
/// on the phone's).
private struct StyledText: View {
    let content: String
    let t: UiText
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let size = typeSize.scaled(CGFloat(t.size ?? Float(defaultTextSize)))
        let lineHeight = CGFloat(t.lineHeight ?? Float(defaultLineHeight))
        var font = Font.system(size: size, weight: t.weight.fontWeight, design: t.mono ? .monospaced : .default)
        if t.italic { font = font.italic() }
        return Text(content)
            .font(font)
            .foregroundStyle(Color(rgba: t.color))
            .underline(t.underline)
            .strikethrough(t.strikethrough)
            .lineSpacing(max(size * (lineHeight - 1.2), 0))
            .multilineTextAlignment(t.align.textAlignment)
            .lineLimit(t.truncate || t.nowrap ? 1 : nil)
            .truncationMode(.tail)
            .fixedSize(horizontal: t.nowrap && !t.truncate, vertical: false)
    }
}

extension UiTextAlign {
    var textAlignment: TextAlignment {
        switch self {
        case .start: .leading
        case .center: .center
        case .end: .trailing
        }
    }

    var frameAlignment: Alignment {
        switch self {
        case .start: .topLeading
        case .center: .top
        case .end: .topTrailing
        }
    }
}

extension FlexAlign {
    init(_ align: UiAlign) {
        switch align {
        case .start: self = .start
        case .center: self = .center
        case .end: self = .end
        case .stretch: self = .stretch
        case .baseline: self = .baseline
        }
    }
}

extension FlexJustify {
    init(_ justify: UiJustify) {
        switch justify {
        case .start: self = .start
        case .center: self = .center
        case .end: self = .end
        case .between: self = .between
        case .around: self = .around
        }
    }
}

extension UiSides {
    var hasAny: Bool { top > 0 || right > 0 || bottom > 0 || left > 0 }
    var insets: EdgeInsets {
        EdgeInsets(
            top: CGFloat(max(top, 0)), leading: CGFloat(max(left, 0)), bottom: CGFloat(max(bottom, 0)),
            trailing: CGFloat(max(right, 0)))
    }
}

/// A node's box model, outside in: margin, opacity, shadow, clip,
/// background, border, touch, size, scroll, padding.
private struct NodeChrome: ViewModifier {
    let node: UiNode
    let ctx: TreeContext
    let key: String
    let parent: ParentInfo
    let fill: (width: Bool, height: Bool)

    func body(content: Content) -> some View {
        let style = node.style
        let interactive = node.onTap != nil || node.onLongPress != nil
        let hasTooltip = !(node.tooltip ?? "").isEmpty
        let shape = RoundedRectangle(cornerRadius: style.radius >= 9999 ? 9999 : CGFloat(max(style.radius, 0)))
        let isContainer = node.kind == .container
        let isInput = if case .textInput = node.kind { true } else { false }
        let state = interactive || hasTooltip ? ctx.state(key) : nil
        let needsClip =
            style.overflowHidden
            || (style.radius > 0 && (style.background != nil || style.border.hasAny || interactive || isImage))
        let alpha = Double(min(max(style.opacity, 0), 1)) * (state?.dimmed == true ? 0.6 : 1)

        content
            // Padding (inside the scroller, as on the Mac); inputs pad inside their frame.
            .padding(isInput ? EdgeInsets() : style.padding.insets)
            .modifier(Scroll(axis: style.scroll, ctx: ctx, key: key, capHeight: parent.inVerticalScroll && !hasHeight))
            // Leaves fill their box when it's stretched; flex boxes do it themselves.
            .frame(
                maxWidth: !isContainer && fill.width ? .infinity : nil,
                maxHeight: !isContainer && fill.height ? .infinity : nil,
                alignment: leafAlignment)
            // The box's size, then what's drawn on all of it and what's tapped.
            .modifier(Size(style: style, isIcon: isIcon, interactive: interactive))
            .modifier(
                Touch(node: node, ctx: ctx, key: key, interactive: interactive, hasTooltip: hasTooltip, shape: shape))
            .overlay { border(shape) }
            .background { background(shape) }
            .modifier(ClipIf(clip: needsClip, shape: shape))
            .shadow(color: style.shadow ? .black.opacity(0.25) : .clear, radius: style.shadow ? 8 : 0, y: style.shadow ? 4 : 0)
            .opacity(alpha)
            .padding(style.margin.insets)
            .overlay(alignment: .top) {
                if let tip = state?.tooltip {
                    Text(tip)
                        .font(.caption)
                        .foregroundStyle(HalColors.text)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                        .background(HalColors.menuBg, in: RoundedRectangle(cornerRadius: HalRadii.item))
                        .overlay(RoundedRectangle(cornerRadius: HalRadii.item).strokeBorder(HalColors.borderStrong))
                        .fixedSize()
                        .offset(y: -36)
                        .onTapGesture { state?.tooltip = nil }
                        .accessibilityIdentifier("node.tooltip")
                }
            }
    }

    private var isImage: Bool { if case .image = node.kind { true } else { false } }
    private var isIcon: Bool { if case .icon = node.kind { true } else { false } }
    private var hasHeight: Bool {
        if case .points = node.style.height { return true }
        if case .points = node.style.maxHeight { return true }
        return false
    }

    private var leafAlignment: Alignment {
        switch node.kind {
        case .text: node.style.text.align.frameAlignment
        case .spinner, .icon: .center
        default: .topLeading
        }
    }

    @ViewBuilder private func background(_ shape: RoundedRectangle) -> some View {
        switch node.style.background {
        case .color(let rgba):
            shape.fill(Color(rgba: rgba))
        case .gradient(let angle, let start, let startAt, let end, let endAt):
            if angle.isFinite, startAt.isFinite, endAt.isFinite {
                GeometryReader { geo in
                    let (s, e) = cssGradientPoints(angle: CGFloat(angle), size: geo.size)
                    shape.fill(
                        LinearGradient(
                            stops: [
                                .init(color: Color(rgba: start), location: CGFloat(min(max(startAt, 0), 1))),
                                .init(color: Color(rgba: end), location: CGFloat(min(max(endAt, 0), 1))),
                            ], startPoint: s, endPoint: e))
                }
            }
        case nil:
            EmptyView()
        }
    }

    @ViewBuilder private func border(_ shape: RoundedRectangle) -> some View {
        let b = node.style.border
        if b.hasAny {
            let color = node.style.borderColor.map { Color(rgba: $0) } ?? HalColors.border
            if b.top == b.right && b.right == b.bottom && b.bottom == b.left {
                shape.strokeBorder(color, lineWidth: CGFloat(b.top))
            } else {
                SideBorders(sides: b, color: color)
            }
        }
    }
}

/// CSS `linear-gradient` angles (0° runs bottom to top, 90° left to
/// right) as unit points over the box's projected half-diagonal.
func cssGradientPoints(angle: CGFloat, size: CGSize) -> (UnitPoint, UnitPoint) {
    guard size.width > 0, size.height > 0 else { return (.top, .bottom) }
    let rad = angle * .pi / 180
    let dx = sin(rad)
    let dy = -cos(rad)
    let half = (abs(dx) * size.width + abs(dy) * size.height) / 2
    let cx = size.width / 2
    let cy = size.height / 2
    return (
        UnitPoint(x: (cx - dx * half) / size.width, y: (cy - dy * half) / size.height),
        UnitPoint(x: (cx + dx * half) / size.width, y: (cy + dy * half) / size.height)
    )
}

/// Borders on some sides only (a header's `border_b`).
private struct SideBorders: View {
    let sides: UiSides
    let color: Color

    var body: some View {
        Canvas { ctx, size in
            func line(_ a: CGPoint, _ b: CGPoint, _ w: Float) {
                guard w > 0 else { return }
                var p = Path()
                p.move(to: a)
                p.addLine(to: b)
                ctx.stroke(p, with: .color(color), lineWidth: CGFloat(w))
            }
            let t = CGFloat(sides.top) / 2
            let b = size.height - CGFloat(sides.bottom) / 2
            let l = CGFloat(sides.left) / 2
            let r = size.width - CGFloat(sides.right) / 2
            line(CGPoint(x: 0, y: t), CGPoint(x: size.width, y: t), sides.top)
            line(CGPoint(x: 0, y: b), CGPoint(x: size.width, y: b), sides.bottom)
            line(CGPoint(x: l, y: 0), CGPoint(x: l, y: size.height), sides.left)
            line(CGPoint(x: r, y: 0), CGPoint(x: r, y: size.height), sides.right)
        }
        .allowsHitTesting(false)
    }
}

/// Min and max sizes first, then the explicit size, then the aspect ratio.
private struct Size: ViewModifier {
    let style: UiStyle
    let isIcon: Bool
    let interactive: Bool

    func body(content: Content) -> some View {
        let minW = points(style.minWidth)
        let maxW = points(style.maxWidth)
        let minH = points(style.minHeight)
        let maxH = points(style.maxHeight)
        var w = points(style.width).map { interactive ? max($0, 40) : $0 }
        var h = points(style.height).map { interactive ? max($0, 40) : $0 }
        if isIcon && style.width == nil && style.height == nil {
            w = 16
            h = 16
        }
        // Touch targets: 44 points at least, unless the plugin sized it.
        let touchMin: CGFloat? = interactive && style.width == nil && style.height == nil ? 44 : nil
        let ratio = style.aspectRatio.flatMap { $0.isFinite && $0 > 0 ? CGFloat($0) : nil }
        return
            content
            .frame(width: w, height: h)
            .frame(
                minWidth: minW ?? touchMin, maxWidth: maxW, minHeight: minH ?? touchMin, maxHeight: maxH)
            .modifier(Aspect(ratio: ratio))
    }

    private func points(_ length: UiLength?) -> CGFloat? {
        if case .points(let v) = length { return CGFloat(max(v, 0)) }
        return nil
    }
}

private struct Aspect: ViewModifier {
    let ratio: CGFloat?

    func body(content: Content) -> some View {
        if let ratio { content.aspectRatio(ratio, contentMode: .fit) } else { content }
    }
}

/// A node's scrolling: down (capped in height inside another vertical
/// scroller), or sideways.
private struct Scroll: ViewModifier {
    let axis: UiScroll
    let ctx: TreeContext
    let key: String
    let capHeight: Bool

    func body(content: Content) -> some View {
        switch axis {
        case .y:
            let end = ctx.scrollEnd.keys.contains(key) ? ctx.scrollEnd.padding : 0
            ScrollView(.vertical) {
                content.padding(.bottom, end)
            }
            .frame(maxHeight: capHeight ? 320 : nil)
        case .x, .xOnly:
            ScrollView(.horizontal, showsIndicators: false) { content }
        case .none:
            content
        }
    }
}

/// Taps and long presses: the tap goes to the Mac with immediate feedback
/// (a press, haptics); a long press fires its own action, else shows the
/// tooltip.
private struct Touch: ViewModifier {
    let node: UiNode
    let ctx: TreeContext
    let key: String
    let interactive: Bool
    let hasTooltip: Bool
    let shape: RoundedRectangle

    func body(content: Content) -> some View {
        if let tap = node.onTap, node.onLongPress == nil && !hasTooltip {
            Button {
                ctx.tap(key, tap) { ctx.machine.plugins.view(ctx.view)?.state.tree?.sceneKey(named: $0) }
            } label: {
                content.contentShape(shape)
            }
            .buttonStyle(PressStyle())
            .accessibilityIdentifier("node:\(node.key)")
        } else if interactive || hasTooltip {
            content
                .contentShape(shape)
                .onTapGesture {
                    if let tap = node.onTap {
                        ctx.tap(key, tap) { ctx.machine.plugins.view(ctx.view)?.state.tree?.sceneKey(named: $0) }
                    }
                }
                .onLongPressGesture(minimumDuration: 0.45) {
                    ctx.longPress(key, node.onLongPress, tooltip: node.tooltip)
                }
                .accessibilityAddTraits(node.onTap != nil ? .isButton : [])
                .accessibilityIdentifier("node:\(node.key)")
        } else {
            content
        }
    }
}

private struct ClipIf: ViewModifier {
    let clip: Bool
    let shape: RoundedRectangle

    func body(content: Content) -> some View {
        if clip { content.clipShape(shape) } else { content }
    }
}

/// Pressed: a little smaller and dimmer, at once (the Mac answers later).
struct PressStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? 0.96 : 1)
            .opacity(configuration.isPressed ? 0.85 : 1)
            .animation(.easeOut(duration: 0.12), value: configuration.isPressed)
    }
}

/// The vector scene a node shows: a dot until it comes; a tap outside its
/// hotspots opens it full screen (unless it pans and zooms in place).
private struct VectorNode: View {
    let ctx: TreeContext
    let sceneKey: String
    let style: UiStyle
    @State private var view = VectorView()

    var body: some View {
        if let scene = ctx.store.scene(sceneKey).scene {
            let expand = ctx.onExpandVector
            SceneCanvas(
                scene: scene, tint: Color(rgba: style.text.color), view: style.panZoom ? view : VectorView(),
                panZoom: style.panZoom, onViewChange: style.panZoom ? { view = $0 } : nil,
                onHotspotAction: ctx.hotspot,
                onTapBackground: !style.panZoom && expand != nil ? { expand?(scene) } : nil
            )
            .accessibilityElement()
            .accessibilityLabel(PluginStrings.diagram)
            .accessibilityAddTraits(.isImage)
            .accessibilityIdentifier("vector:\(sceneName(sceneKey) ?? sceneKey)")
        } else {
            PulsingDot(size: 6, label: Strings.loading).frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

/// A built-in icon from the Mac, in the node's text color.
struct IconNode: View {
    let store: PluginStore
    let machine: Machine
    let name: String
    let tint: Color

    var body: some View {
        if let scene = store.icon(name, connected: machine.connection.isConnected).scene {
            SceneCanvas(scene: scene, tint: tint, interactive: false)
        } else {
            Color.clear
        }
    }
}

/// A picture on the Mac.
struct PluginImage: View {
    let store: PluginStore
    let ref: String
    let cover: Bool
    @State private var image: UIImage?

    /// Refs are the Mac's: two Macs may use the same one.
    private var cacheKey: NSString { "\(store.instanceId):\(ref)" as NSString }

    var body: some View {
        Group {
            if let image {
                Image(uiImage: image)
                    .resizable()
                    .aspectRatio(contentMode: cover ? .fill : .fit)
            } else {
                Color.clear
            }
        }
        .task(id: ref) {
            if let cached = PluginImageCache.shared.object(forKey: cacheKey) {
                image = cached
                return
            }
            guard let data = try? await store.image(ref),
                let loaded = UIImage(data: data.bytes, scale: CGFloat(max(data.scale, 1)))
            else { return }
            PluginImageCache.shared.setObject(loaded, forKey: cacheKey)
            image = loaded
        }
    }
}

private enum PluginImageCache {
    static let shared: NSCache<NSString, UIImage> = {
        let cache = NSCache<NSString, UIImage>()
        cache.countLimit = 64
        return cache
    }()
}

/// The pulsing activity dot (Android's `PulsingDot`). Core Animation runs
/// it on the render server, so nothing on the main thread draws per frame.
struct PulsingDot: UIViewRepresentable {
    var size: CGFloat = 8
    var color: Color = HalColors.accent
    /// When set (for standalone loading states without adjacent text), exposes
    /// the dot as a VoiceOver element with this label.
    var label: String? = nil

    func makeUIView(context: Context) -> PulseView { PulseView() }

    func updateUIView(_ view: PulseView, context: Context) {
        view.update(size: size, color: UIColor(color), label: label)
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: PulseView, context: Context) -> CGSize? {
        CGSize(width: proposal.width ?? size, height: proposal.height ?? size)
    }

    final class PulseView: UIView {
        private let dot = CALayer()
        private var size: CGFloat = 8
        private var dynamicColor: UIColor = UIColor(HalColors.accent)
        private var reduceMotionObserver: NSObjectProtocol?

        override init(frame: CGRect) {
            super.init(frame: frame)
            isAccessibilityElement = false
            isUserInteractionEnabled = false
            layer.addSublayer(dot)
            registerForTraitChanges([UITraitUserInterfaceStyle.self, HalVariantTrait.self]) { (self: PulseView, _) in
                self.applyColor()
            }
            reduceMotionObserver = NotificationCenter.default.addObserver(
                forName: UIAccessibility.reduceMotionStatusDidChangeNotification, object: nil, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.applyAnimation() }
            }
            applyAnimation()
        }

        deinit {
            if let reduceMotionObserver { NotificationCenter.default.removeObserver(reduceMotionObserver) }
        }

        required init?(coder: NSCoder) { fatalError("not from a nib") }

        func update(size: CGFloat, color: UIColor, label: String?) {
            self.size = size
            dynamicColor = color
            isAccessibilityElement = label != nil
            accessibilityLabel = label
            applyColor()
            applyAnimation()
            setNeedsLayout()
        }

        private func applyColor() {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            dot.backgroundColor = dynamicColor.resolvedColor(with: traitCollection).cgColor
            CATransaction.commit()
        }

        private func applyAnimation() {
            // Held still under UI tests or Reduce Motion (solid at 0.85 opacity).
            if UITestMode.active {
                dot.removeAnimation(forKey: "pulse")
                dot.opacity = 1
                return
            }
            if UIAccessibility.isReduceMotionEnabled {
                dot.removeAnimation(forKey: "pulse")
                dot.opacity = 0.85
                return
            }
            dot.opacity = 1
            guard dot.animation(forKey: "pulse") == nil else { return }
            let pulse = CABasicAnimation(keyPath: "opacity")
            pulse.fromValue = 1
            pulse.toValue = 0.35
            pulse.duration = 0.8
            pulse.autoreverses = true
            pulse.repeatCount = .infinity
            pulse.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            // Kept when the layer leaves the window or the app the screen.
            pulse.isRemovedOnCompletion = false
            dot.add(pulse, forKey: "pulse")
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            dot.frame = CGRect(x: (bounds.width - size) / 2, y: (bounds.height - size) / 2, width: size, height: size)
            dot.cornerRadius = size / 2
            CATransaction.commit()
        }
    }
}
