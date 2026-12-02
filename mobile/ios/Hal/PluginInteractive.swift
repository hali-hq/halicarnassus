import SwiftUI

// Interactive plugin panels (T-egkd; Android's `PluginInteractive.kt`):
// text inputs, menus and popovers, lazy lists, splits, read-only terminals
// and files, a panel's ⋮ commands, and the banner a refused capability
// shows.

/// Panels this wide and wider show splits side by side.
let wideMinWidth: CGFloat = 660

// MARK: Pure helpers

/// Whether a text input takes the value a new tree brings (Android's
/// `shouldAdoptCoreInputValue`): the core echoes what the phone sent unless
/// the plugin set the field (cleared it after a submit, say).
func shouldAdoptCoreValue(
    focused: Bool, local: String, lastCore: String, lastSent: String, core: String, rev: UInt64, sentAtRev: UInt64?
) -> Bool {
    if core == local { return false }
    if let sentAtRev, rev > sentAtRev, core != lastSent { return true }
    if core == lastCore { return false }
    return !focused || core != lastSent
}

/// A lazy list's keys made unique (a list's keys may repeat).
func uniqueKeys(_ items: [String]) -> [String] {
    var seen: [String: Int] = [:]
    return items.map { key in
        let n = seen[key, default: 0]
        seen[key] = n + 1
        return n == 0 ? key : "\(key)\u{0}#\(n)"
    }
}

/// The rows to ask for around those on screen: 5 before, 10 after.
func rowRequestRange(total: Int, first: Int?, visible: Int) -> Range<Int> {
    guard total > 0 else { return 0..<0 }
    let f = min(max(first ?? 0, 0), total - 1)
    let span = visible > 0 ? visible : 16
    return max(f - 5, 0)..<min(f + span + 10, total)
}

/// The rows on screen, kept out of SwiftUI's sight: a row scrolling in
/// or out asks for what's needed without redrawing the whole list.
final class VisibleRows {
    private(set) var rows: Set<Int> = []
    func insert(_ row: Int) { rows.insert(row) }
    func remove(_ row: Int) { rows.remove(row) }
}

/// The rows a list asked for last.
final class AskedRows {
    var range: Range<Int>?
}

/// Each split pane's share: the plugin's when it's a positive number, else 1.
func splitWeights(_ count: Int, _ sizes: [Float]) -> [CGFloat] {
    (0..<max(count, 0)).map { i in
        let raw = i < sizes.count ? sizes[i] : 0
        return raw.isFinite && raw > 0 ? CGFloat(raw) : 1
    }
}

// MARK: Text input

struct PluginTextInput: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    let ctx: TreeContext
    let id: String
    let value: String
    let placeholder: String
    let maxLines: Int
    let multiline: Bool
    let style: UiStyle

    @State private var text: String
    @State private var lastCore: String
    @State private var lastSent: String
    @State private var sentAtRev: UInt64?
    @State private var debounce: Task<Void, Never>?
    @FocusState private var focused: Bool

    init(
        ctx: TreeContext, id: String, value: String, placeholder: String, maxLines: Int, multiline: Bool,
        style: UiStyle
    ) {
        self.ctx = ctx
        self.id = id
        self.value = value
        self.placeholder = placeholder
        self.maxLines = maxLines
        self.multiline = multiline
        self.style = style
        _text = State(initialValue: value)
        _lastCore = State(initialValue: value)
        _lastSent = State(initialValue: value)
    }

    var body: some View {
        let t = style.text
        let size = typeSize.scaled(CGFloat(t.size ?? 15))
        let explicitChrome = style.background != nil || style.border.hasAny
        let shape = RoundedRectangle(cornerRadius: explicitChrome ? CGFloat(style.radius) : HalRadii.control)
        let rev = ctx.rev
        TextField(
            "", text: $text, prompt: Text(placeholder).foregroundStyle(HalColors.textFaint),
            axis: multiline ? .vertical : .horizontal
        )
        .lineLimit(multiline ? 1...max(maxLines, 2) : 1...1)
        .font(.system(size: size, weight: t.weight.fontWeight, design: t.mono ? .monospaced : .default))
        .foregroundStyle(Color(rgba: t.color))
        .tint(HalColors.accent)
        .focused($focused)
        .submitLabel(multiline ? .return : .send)
        .onSubmit { if !multiline { send(.submit) } }
        .padding(style.padding.hasAny ? style.padding.insets : EdgeInsets(top: 10, leading: 12, bottom: 10, trailing: 12))
        .frame(minHeight: 44, alignment: multiline ? .topLeading : .leading)
        .background {
            if !explicitChrome { shape.fill(HalColors.surfaceOpaque) }
        }
        .overlay {
            if !explicitChrome {
                shape.strokeBorder(focused ? HalColors.accent : HalColors.border, lineWidth: 1)
            } else if focused {
                shape.strokeBorder(HalColors.accent, lineWidth: 1.5)
            }
        }
        .accessibilityLabel(placeholder)
        .accessibilityIdentifier("input:\(id)")
        .onChange(of: text) { _, now in
            debounce?.cancel()
            guard now != lastSent else { return }
            sentAtRev = nil
            debounce = Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(300))
                guard !Task.isCancelled else { return }
                send(.changed)
            }
        }
        .onChange(of: focused) { _, now in
            if now {
                ctx.store.input(ctx.view, input: id, text: text, cursor: cursor, event: .focus)
            } else {
                flush()
                ctx.store.input(ctx.view, input: id, text: text, cursor: cursor, event: .blur)
            }
        }
        .onChange(of: rev) { _, rev in adopt(rev: rev) }
        .onChange(of: value) { _, _ in adopt(rev: ctx.rev) }
        .onAppear { ctx.store.view(ctx.view)?.inputFlushers[id] = flush }
        .onDisappear {
            ctx.store.view(ctx.view)?.inputFlushers[id] = nil
            flush()
            if focused {
                ctx.store.input(ctx.view, input: id, text: text, cursor: cursor, event: .blur)
            }
        }
    }

    /// The cursor, as a UTF-8 offset: SwiftUI's field doesn't say where it
    /// is, so at the end, where typing leaves it.
    private var cursor: UInt32 { UInt32(text.utf8.count) }

    /// Sends what's typed now, if it hasn't gone yet.
    private func flush() {
        debounce?.cancel()
        debounce = nil
        if text != lastSent { send(.changed) }
    }

    private func send(_ event: InputEvent) {
        debounce?.cancel()
        debounce = nil
        lastSent = text
        sentAtRev = ctx.rev
        ctx.store.input(ctx.view, input: id, text: text, cursor: cursor, event: event)
    }

    private func adopt(rev: UInt64) {
        if shouldAdoptCoreValue(
            focused: focused, local: text, lastCore: lastCore, lastSent: lastSent, core: value, rev: rev,
            sentAtRev: sentAtRev)
        {
            debounce?.cancel()
            debounce = nil
            lastSent = value
            sentAtRev = nil
            text = value
        } else if let sent = sentAtRev, rev > sent, value == lastSent {
            sentAtRev = nil
        }
        lastCore = value
    }
}

// MARK: Overlays

/// A node's overlay (the first among its children), presented while the
/// tree has it: a popover anchored to the node on wide screens, a sheet on a
/// phone. Swiping it away or tapping outside fires its `dismiss`. Every
/// node has this modifier, menu or not, so a menu opening or closing
/// doesn't give the node's subtree a new identity (its inputs, lists and
/// slots keep their state).
struct OverlayPresenter: ViewModifier {
    let overlay: RNode?
    let ctx: TreeContext
    let scope: String
    /// Dismissed here, until the tree changes.
    @State private var dismissedAt: UInt64?

    func body(content: Content) -> some View {
        let shown = overlay != nil && dismissedAt != ctx.rev
        content.popover(
            isPresented: Binding(
                get: { shown },
                set: { now in
                    guard !now, shown else { return }
                    dismissedAt = ctx.rev
                    if let dismiss = overlay?.overlay?.dismiss { ctx.store.action(ctx.view, dismiss) }
                }),
            attachmentAnchor: .rect(.bounds),
            arrowEdge: overlay?.overlay.map { [.aboveLeft, .aboveRight].contains($0.anchor) } == true ? .bottom : .top
        ) {
            if let overlay {
                OverlayContent(overlay: overlay, ctx: ctx, scope: scope)
                    .presentationCompactAdaptation(.sheet)
                    .presentationDragIndicator(.visible)
                    .presentationBackground(HalColors.menuBg)
            }
        }
    }
}

private struct OverlayContent: View {
    let overlay: RNode
    let ctx: TreeContext
    let scope: String
    /// Measured height of the overlay's items so short menus wrap tightly
    /// instead of opening to a half-screen `.medium` detent.
    @State private var measuredHeight: CGFloat = 200

    var body: some View {
        // A desktop popover's own card (one plain column) goes: its rows span the sheet.
        let items: [RNode] = {
            if overlay.children.count == 1, let only = overlay.children.first, only.node.kind == .container,
                !only.children.isEmpty, only.node.onTap == nil, only.node.style.direction != .row,
                !only.node.style.wrap
            {
                return only.children
            }
            return overlay.children
        }()
        let parent = ParentInfo(direction: nil, inOverlay: true, scope: scope, inVerticalScroll: true)
        ScrollView {
            VStack(alignment: .leading, spacing: 2) {
                ForEach(items, id: \.key) { item in
                    NodeView(node: item, ctx: ctx, parent: parent, fill: NodeView.childFill(item.node.style, parent: parent))
                        .equatable()
                }
            }
            .padding(.horizontal, 8)
            .padding(.top, 16)
            .padding(.bottom, 16)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height in
                if height > 0 { measuredHeight = ceil(height) + 12 }
            }
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(minWidth: 220, idealWidth: 320, maxWidth: 420)
        .presentationDetents([.height(max(180, min(measuredHeight, 520))), .large])
        .accessibilityIdentifier("plugin.overlay")
    }
}

// MARK: Lazy list

struct PluginLazyList: View {
    let ctx: TreeContext
    let id: String
    let items: [String]
    let followTail: Bool
    let endPadding: CGFloat
    let scope: String

    @State private var visible = VisibleRows()
    @State private var asked = AskedRows()

    var body: some View {
        let view = ctx.store.view(ctx.view)
        let rows = view?.rows[id] ?? [:]
        let keys = uniqueKeys(items)
        let connected = ctx.machine.connection.isConnected
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(Array(keys.enumerated()), id: \.element) { index, key in
                        Group {
                            if let row = rows[items[index]], let root = row.root {
                                let rowCtx = ParentInfo(direction: nil, scope: "\(scope)row:\(id):\(key)/")
                                NodeView(node: root, ctx: ctx, parent: rowCtx, fill: (true, false)).equatable()
                            } else {
                                HStack {
                                    RoundedRectangle(cornerRadius: HalRadii.badge)
                                        .fill(HalColors.surfaceHover)
                                        .frame(height: 12)
                                        .containerRelativeFrame(.horizontal) { w, _ in w * 0.55 }
                                    Spacer(minLength: 0)
                                }
                                .padding(.horizontal, 12)
                                .frame(height: 44)
                            }
                        }
                        .id(key)
                        .onAppear {
                            visible.insert(index)
                            request(connected)
                        }
                        .onDisappear { visible.remove(index) }
                    }
                }
                .padding(.bottom, endPadding)
            }
            .onChange(of: items) { _, _ in
                // New keys in the same range: ask again (the core asks the Mac only for those it lacks).
                asked.range = nil
                request(connected)
            }
            .onChange(of: connected) { _, now in
                asked.range = nil
                request(now)
            }
            .onAppear { request(connected) }
            .onChange(of: keys.last) { _, last in
                if followTail, let last { proxy.scrollTo(last, anchor: .bottom) }
            }
            .onChange(of: followTail) { _, on in
                if on, let last = keys.last { proxy.scrollTo(last, anchor: .bottom) }
            }
        }
    }

    private func request(_ connected: Bool) {
        guard connected, !items.isEmpty else { return }
        let range = rowRequestRange(total: items.count, first: visible.rows.min(), visible: visible.rows.count)
        guard range != asked.range else { return }
        asked.range = range
        ctx.store.listRows(ctx.view, list: id, start: range.lowerBound, count: range.count)
    }
}

// MARK: Split

struct PluginSplit: View {
    let ctx: TreeContext
    let id: String
    let horizontal: Bool
    let sizes: [Float]
    let titles: [String]
    let panes: [RNode]

    @State private var selected = 0

    var body: some View {
        GeometryReader { geo in
            let wide = geo.size.width >= wideMinWidth
            let parent = ParentInfo(direction: nil, scope: "")
            if panes.count <= 1 {
                if let only = panes.first { pane(only, parent) }
            } else if !wide {
                let current = min(selected, panes.count - 1)
                VStack(spacing: 0) {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 4) {
                            ForEach(panes.indices, id: \.self) { i in
                                let title = i < titles.count && !titles[i].isEmpty ? titles[i] : "\(i + 1)"
                                TabButton(title: title, selected: i == current) {
                                    Haptics.click()
                                    selected = i
                                }
                                .accessibilityIdentifier("split.tab")
                            }
                        }
                        .padding(.horizontal, 6)
                    }
                    .frame(minHeight: 44)
                    .background(HalColors.surfaceOpaque)
                    HalDivider()
                    pane(panes[current], parent)
                        .padding(.top, 8)
                        .id(panes[current].key)
                }
            } else {
                let weights = splitWeights(panes.count, sizes)
                let total = weights.reduce(0, +)
                let length = horizontal ? geo.size.width : geo.size.height
                let room = max(length - CGFloat(panes.count - 1), 0)
                let stack = horizontal ? AnyLayout(HStackLayout(spacing: 0)) : AnyLayout(VStackLayout(spacing: 0))
                stack {
                    ForEach(panes.indices, id: \.self) { i in
                        if i > 0 {
                            Rectangle().fill(HalColors.border)
                                .frame(width: horizontal ? 1 : nil, height: horizontal ? nil : 1)
                        }
                        let share = room * weights[i] / total
                        pane(panes[i], parent)
                            .padding(horizontal ? .horizontal : .vertical, 4)
                            .frame(width: horizontal ? share : nil, height: horizontal ? nil : share)
                    }
                }
            }
        }
        .frame(minHeight: 360)
    }

    private func pane(_ node: RNode, _ parent: ParentInfo) -> some View {
        NodeView(node: node, ctx: ctx, parent: parent, fill: (true, true))
            .equatable()
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }
}

/// A tab with the accent underline when chosen.
struct TabButton: View {
    let title: String
    let selected: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Text(title)
                .font(.subheadline.weight(selected ? .semibold : .regular))
                .foregroundStyle(selected ? HalColors.text : HalColors.textMuted)
                .lineLimit(1)
                .padding(.horizontal, 12)
                .frame(minHeight: 44)
                .overlay(alignment: .bottom) {
                    if selected {
                        Capsule().fill(HalColors.accent).frame(height: 2).padding(.horizontal, 10)
                    }
                }
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? [.isSelected, .isButton] : .isButton)
    }
}

// MARK: Terminal

/// A terminal's screen, read only: fetched when shown, and again (at most
/// once a second) while it's on screen and has new output.
struct PluginTerminal: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    let ctx: TreeContext
    let process: String
    let style: UiStyle
    /// Not inside another vertical scroller: fill the box.
    let bounded: Bool

    @State private var screen: TerminalScreen?
    @State private var failed = false
    @State private var lastFetch: Date?
    @State private var retry = 0

    var body: some View {
        let tick = ctx.store.view(ctx.view)?.terminalTicks[process] ?? 0
        let connected = ctx.machine.connection.isConnected
        CodeFrame(style: style) {
            Group {
                if let screen, screen.lines.contains(where: { !$0.isEmpty }) {
                    ScrollView([.vertical, .horizontal]) {
                        Text(screen.lines.joined(separator: "\n"))
                            .font(.code(12.5, typeSize))
                            .foregroundStyle(HalColors.text)
                            .lineSpacing(3)
                            .fixedSize()
                            .textSelection(.enabled)
                            .padding(10)
                    }
                } else if screen != nil {
                    centered(Text(PluginStrings.terminalEmpty))
                } else if failed {
                    VStack(spacing: 6) {
                        Text(PluginStrings.terminalFailed).font(.footnote).foregroundStyle(HalColors.textFaint)
                        Button {
                            Haptics.click()
                            failed = false
                            lastFetch = nil
                            retry += 1
                        } label: {
                            Text(PluginStrings.retry)
                                .font(.callout.weight(.medium))
                                .foregroundStyle(HalColors.accent)
                                .padding(.horizontal, 12)
                                .frame(minHeight: 44)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else {
                    PulsingDot(size: 8, label: Strings.loading).frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .frame(minHeight: bounded ? nil : 120, maxHeight: bounded ? .infinity : 260)
        }
        .task(id: "\(tick):\(connected):\(retry)") {
            guard connected else { return }
            if let lastFetch {
                let wait = 1 - Date().timeIntervalSince(lastFetch)
                if wait > 0 { try? await Task.sleep(for: .seconds(wait)) }
            }
            guard !Task.isCancelled else { return }
            lastFetch = Date()
            do {
                screen = try await ctx.store.terminalScreen(ctx.view, process: process)
            } catch {
                if screen == nil { failed = true }
            }
        }
        .accessibilityIdentifier("plugin.terminal")
    }

    private func centered(_ text: Text) -> some View {
        text.font(.footnote).foregroundStyle(HalColors.textFaint).frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

/// The code card a terminal or file sits in, unless the plugin drew its own.
private struct CodeFrame<Content: View>: View {
    let style: UiStyle
    @ViewBuilder let content: () -> Content

    var body: some View {
        let own = style.background != nil || style.border.hasAny
        let shape = RoundedRectangle(cornerRadius: HalRadii.card)
        if own {
            content()
        } else {
            content()
                .background(HalColors.codeCanvas, in: shape)
                .clipShape(shape)
                .overlay(shape.strokeBorder(HalColors.border))
        }
    }
}

// MARK: File

/// A file, read only: its lines a page at a time as they scroll into view
/// (30 pages kept), with line numbers when asked. Long lines scroll sideways
/// together.
struct PluginFileView: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    let ctx: TreeContext
    let file: UInt32
    let lineNumbers: Bool
    let style: UiStyle
    let bounded: Bool
    let endPadding: CGFloat

    private static let pageSize = 100
    private static let maxPages = 30

    @State private var pages: [Int: [String]] = [:]
    @State private var order: [Int] = []
    @State private var inFlight: Set<Int> = []
    @State private var total: UInt64 = 0
    @State private var loaded = false
    @State private var failed = false
    @State private var visible = VisibleRows()
    @State private var retry = 0

    var body: some View {
        let connected = ctx.machine.connection.isConnected
        let digits = max(String(max(total, 1)).count, 3)
        CodeFrame(style: style) {
            Group {
                if !loaded && failed {
                    VStack(spacing: 6) {
                        Text(PluginStrings.fileFailed).font(.footnote).foregroundStyle(HalColors.textFaint)
                        Button {
                            Haptics.click()
                            failed = false
                            retry += 1
                        } label: {
                            Text(PluginStrings.retry)
                                .font(.callout.weight(.medium))
                                .foregroundStyle(HalColors.accent)
                                .padding(.horizontal, 12)
                                .frame(minHeight: 44)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else if !loaded {
                    HStack(spacing: 8) {
                        PulsingDot(size: 8)
                        Text(PluginStrings.fileLoading).font(.caption).foregroundStyle(HalColors.textFaint)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else if total == 0 {
                    Text(PluginStrings.fileEmpty).font(.footnote).foregroundStyle(HalColors.textFaint)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else {
                    ScrollView([.vertical, .horizontal]) {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            ForEach(0..<Int(min(total, UInt64(Int32.max))), id: \.self) { index in
                                let line = pages[index / Self.pageSize].flatMap {
                                    index % Self.pageSize < $0.count ? $0[index % Self.pageSize] : nil
                                }
                                HStack(alignment: .top, spacing: 10) {
                                    if lineNumbers {
                                        Text("\(index + 1)")
                                            .font(.code(12, typeSize))
                                            .foregroundStyle(HalColors.textFaint)
                                            .frame(width: CGFloat(digits) * typeSize.scaled(8.5), alignment: .trailing)
                                    }
                                    Text(line ?? " ")
                                        .font(.code(12.5, typeSize))
                                        .foregroundStyle(HalColors.text)
                                        .fixedSize()
                                }
                                .frame(minHeight: typeSize.scaled(18))
                                .padding(.leading, lineNumbers ? 4 : 10)
                                .padding(.trailing, 12)
                                .onAppear {
                                    visible.insert(index)
                                    fetchVisible(connected)
                                }
                                .onDisappear { visible.remove(index) }
                            }
                        }
                        .padding(.vertical, 6)
                        .padding(.bottom, endPadding)
                    }
                }
            }
            .frame(height: bounded ? nil : 320)
            .frame(maxHeight: bounded ? .infinity : nil)
        }
        .task(id: "\(connected):\(retry)") {
            if connected { await fetch(0) }
        }
        .accessibilityIdentifier("plugin.file")
    }

    /// The pages on screen, and one either side, that aren't here yet.
    private func fetchVisible(_ connected: Bool) {
        let rows = visible.rows
        guard connected, let first = rows.min(), let last = rows.max(), total > 0 else { return }
        let maxPage = Int((total - 1) / UInt64(Self.pageSize))
        let firstPage = min(first / Self.pageSize, maxPage)
        let lastPage = min(max(last / Self.pageSize, firstPage), maxPage)
        for page in max(firstPage - 1, 0)...min(lastPage + 1, maxPage) where pages[page] == nil && !inFlight.contains(page) {
            Task { await fetch(page, keep: firstPage...lastPage) }
        }
    }

    private func fetch(_ page: Int, keep: ClosedRange<Int> = 0...0) async {
        guard page >= 0, pages[page] == nil, inFlight.insert(page).inserted else { return }
        defer { inFlight.remove(page) }
        let start = UInt64(page * Self.pageSize)
        do {
            let lines = try await ctx.store.fileLines(ctx.view, file: file, start: start, count: UInt32(Self.pageSize))
            pages[page] = lines.lines
            order.removeAll { $0 == page }
            order.append(page)
            while order.count > Self.maxPages, let old = order.first(where: { $0 != page && !keep.contains($0) }) {
                order.removeAll { $0 == old }
                pages[old] = nil
            }
            total = max(lines.total, start + UInt64(lines.lines.count))
            loaded = true
            failed = false
        } catch {
            if !loaded { failed = true }
        }
    }
}

// MARK: Panel chrome

/// A panel's ⋮ commands, as a sheet: toggles show a tick, matching `ModelSheet` / `ModeSheet`.
struct PanelCommandsSheet: View {
    let title: String
    let commands: [UiCommand]
    let onRun: (UiCommand) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var measuredHeight: CGFloat = 240

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 4) {
                SheetHeading(text: title)
                    .padding(.top, 20)
                    .padding(.bottom, 6)
                ForEach(commands, id: \.name) { command in
                    let on = command.on == true
                    Button {
                        Haptics.click()
                        onRun(command)
                        dismiss()
                    } label: {
                        HStack(spacing: 12) {
                            Text(displayTitle(command))
                                .font(.body.weight(on ? .semibold : .regular))
                                .foregroundStyle(HalColors.text)
                            Spacer(minLength: 0)
                            if on {
                                Image(systemName: "checkmark")
                                    .font(.body.weight(.semibold))
                                    .foregroundStyle(HalColors.accent)
                            }
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 10)
                        .frame(minHeight: 48)
                        .background(
                            on ? HalColors.selection : .clear,
                            in: RoundedRectangle(cornerRadius: HalRadii.control)
                        )
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityAddTraits(on ? .isSelected : [])
                    .accessibilityIdentifier("panel.command")
                }
            }
            .padding(.horizontal, 16)
            .padding(.bottom, 16)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height in
                if height > 0 { measuredHeight = ceil(height) + 12 }
            }
        }
        .scrollBounceBehavior(.basedOnSize)
        .background(HalColors.menuBg)
        .presentationDetents([.height(max(200, min(measuredHeight, 520))), .large])
        .presentationDragIndicator(.visible)
        .presentationBackground(HalColors.menuBg)
    }

    /// "Tasks: New issue" in Tasks' menu is "New issue".
    private func displayTitle(_ command: UiCommand) -> String {
        let prefix = "\(title): "
        if command.title.lowercased().hasPrefix(prefix.lowercased()) && command.title.count > prefix.count {
            return String(command.title.dropFirst(prefix.count))
        }
        return command.title
    }
}

/// A ⋮ button for a panel's commands, when it has any.
struct PanelCommandsButton: View {
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: "ellipsis")
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(HalColors.textMuted)
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(PluginStrings.panelCommands)
        .accessibilityIdentifier("panel.commands")
    }
}

/// A calm banner on a panel when a tap needed something the Mac hasn't
/// allowed the plugin: nothing was asked on either device.
struct CapabilityRefusedBanner: View {
    let notice: CapabilityNotice
    let onDismiss: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Image(systemName: "lock").foregroundStyle(HalColors.warning)
                VStack(alignment: .leading, spacing: 2) {
                    Text(PluginStrings.refusedTitle(notice.capability, notice.plugin))
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(HalColors.text)
                    Text(notice.reason.isEmpty ? PluginStrings.refusedHint : notice.reason)
                        .font(.footnote)
                        .foregroundStyle(HalColors.textMuted)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                Button {
                    Haptics.click()
                    onDismiss()
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(HalColors.textMuted)
                        .frame(width: 44, height: 44)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(PluginStrings.dismiss)
                .accessibilityIdentifier("refused.dismiss")
            }
            .padding(.leading, 14)
            .padding(.trailing, 4)
            .padding(.vertical, 8)
            Rectangle().fill(HalColors.warning.opacity(0.35)).frame(height: 1)
        }
        .background(HalColors.warningCardBg)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("refused.banner")
    }
}
