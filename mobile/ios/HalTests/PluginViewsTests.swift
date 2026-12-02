import SwiftUI
import XCTest

@testable import Hal

/// The pure parts of plugin views: trees reusing unchanged nodes, inputs
/// taking the plugin's resets, lazy lists' requests, splits, tab moves,
/// app actions, the vector frame and hit tests, and the theme tokens.
@MainActor
final class PluginViewsTests: XCTestCase {
    private func node(_ key: String, _ kind: UiKind = .container, children: [UInt32] = [], tap: String? = nil)
        -> UiNode
    {
        UiNode(
            kind: kind, key: key, style: style(), children: children, onTap: tap, onLongPress: nil, tooltip: nil)
    }

    private func style() -> UiStyle {
        let sides = UiSides(top: 0, right: 0, bottom: 0, left: 0)
        return UiStyle(
            direction: .column, wrap: false, grow: 0, shrink: 1, gap: 0, alignItems: nil, justify: nil,
            alignSelf: nil, width: nil, height: nil, minWidth: nil, minHeight: nil, maxWidth: nil, maxHeight: nil,
            aspectRatio: nil, padding: sides, margin: sides, position: .relative, top: nil, right: nil, bottom: nil,
            left: nil, overflowHidden: false, scroll: .none, background: nil, border: sides, borderColor: nil,
            radius: 0, shadow: false, opacity: 1, objectCover: false, panZoom: false,
            text: UiText(
                color: 0xffff_ffff, size: nil, weight: .normal, mono: false, italic: false, lineHeight: nil,
                truncate: false, align: .start, nowrap: false, underline: false, strikethrough: false))
    }

    private func tree(rev: UInt64, second: String) -> UiTree {
        UiTree(
            view: 1, rev: rev, root: 0,
            nodes: [
                node("root", children: [1, 2]),
                node("a", .text(content: "same", selectable: false)),
                node("b", .text(content: second, selectable: false)),
            ])
    }

    func testANewTreeReusesTheNodesThatDidntChange() throws {
        let first = RTree(tree(rev: 1, second: "one"), previous: nil)
        let second = RTree(tree(rev: 2, second: "two"), previous: first)
        let a1 = try XCTUnwrap(first.byKey["a"])
        let a2 = try XCTUnwrap(second.byKey["a"])
        XCTAssertTrue(a1 === a2, "an unchanged node is the same object")
        XCTAssertFalse(first.byKey["b"] === second.byKey["b"], "a changed node is new")
        XCTAssertFalse(first.root === second.root, "its parent is new too")
        let third = RTree(tree(rev: 3, second: "two"), previous: second)
        XCTAssertTrue(second.root === third.root, "an unchanged tree is the same tree")
    }

    func testOverlaysAreKeptOutOfTheFlowAndHangFromTheirParent() throws {
        let t = UiTree(
            view: 1, rev: 1, root: 0,
            nodes: [
                node("root", children: [1]),
                node("button", children: [2, 3], tap: "picker"),
                node("label", .text(content: "Status", selectable: false)),
                node("menu", .overlay(anchor: .belowLeft, anchorNode: 1, dismiss: "close"), children: [4]),
                node("option", .text(content: "done", selectable: false)),
            ])
        let r = RTree(t, previous: nil)
        let button = try XCTUnwrap(r.byKey["button"])
        XCTAssertEqual(button.children.map(\.key), ["label"])
        XCTAssertEqual(button.overlayChildren.map(\.key), ["menu"])
        XCTAssertEqual(r.byKey["menu"]?.overlay?.anchorKey, "button")
        XCTAssertEqual(r.byKey["menu"]?.overlay?.dismiss, "close")
    }

    func testABadTreeDoesntLoop() {
        let t = UiTree(view: 1, rev: 1, root: 0, nodes: [node("a", children: [1]), node("b", children: [0, 7])])
        let r = RTree(t, previous: nil)
        XCTAssertEqual(r.root?.children.map(\.key), ["b"])
    }

    func testTheBackActionIsFoundByNameOrArrow() {
        let named = UiTree(view: 1, rev: 1, root: 0, nodes: [node("r", children: [1]), node("x", tap: "phone:back")])
        XCTAssertEqual(RTree(named, previous: nil).backAction, "phone:back")
        let arrow = UiTree(
            view: 1, rev: 1, root: 0,
            nodes: [node("r", children: [1]), node("btn", children: [2], tap: "list"), node("i", .icon(name: "arrow-left"))])
        XCTAssertEqual(RTree(arrow, previous: nil).backAction, "list")
    }

    func testAnInputTakesThePluginsResetButKeepsTyping() {
        // Typing, not sent yet: the core's unchanged value doesn't overwrite it.
        XCTAssertFalse(
            shouldAdoptCoreValue(focused: true, local: "ab", lastCore: "", lastSent: "", core: "", rev: 2, sentAtRev: nil))
        // Sent and submitted; the plugin cleared it (the value stays "" as before).
        XCTAssertTrue(
            shouldAdoptCoreValue(
                focused: true, local: "abc", lastCore: "", lastSent: "abc", core: "", rev: 3, sentAtRev: 2))
        // The echo of what was sent isn't adopted over newer typing.
        XCTAssertFalse(
            shouldAdoptCoreValue(
                focused: true, local: "abcd", lastCore: "", lastSent: "abc", core: "abc", rev: 3, sentAtRev: 2))
        // Unfocused, the plugin's value wins.
        XCTAssertTrue(
            shouldAdoptCoreValue(focused: false, local: "x", lastCore: "x", lastSent: "x", core: "y", rev: 4, sentAtRev: nil))
    }

    func testListsAskForTheRowsAroundThoseOnScreen() {
        XCTAssertEqual(rowRequestRange(total: 100, first: 20, visible: 10), 15..<40)
        XCTAssertEqual(rowRequestRange(total: 100, first: nil, visible: 0), 0..<26)
        XCTAssertEqual(rowRequestRange(total: 12, first: 3, visible: 10), 0..<12)
        XCTAssertEqual(rowRequestRange(total: 0, first: nil, visible: 0), 0..<0)
        XCTAssertEqual(uniqueKeys(["a", "b", "a"]), ["a", "b", "a\u{0}#1"])
    }

    func testSplitsShareByTheirSizes() {
        XCTAssertEqual(splitWeights(3, [2, -1]), [2, 1, 1])
        XCTAssertEqual(splitWeights(2, [.nan, 3]), [1, 3])
    }

    func testTabsMoveWithinTheEnds() {
        XCTAssertEqual(moveTab(["a", "b", "c"], 2, by: -1), ["a", "c", "b"])
        XCTAssertEqual(moveTab(["a", "b", "c"], 0, by: -1), ["a", "b", "c"])
        XCTAssertEqual(moveTab(["a", "b", "c"], 5, by: 1), ["a", "b", "c"])
    }

    func testAppActionsAndSceneNames() {
        XCTAssertEqual(AppAction("app:expand-vector:chart"), .expandVector("chart"))
        XCTAssertNil(AppAction("app:expand-vector:"))
        XCTAssertNil(AppAction("open:1"))
        XCTAssertTrue(AppAction.isApp("app:other"))
        XCTAssertEqual(sceneName("hal.diagrams/flow@3"), "flow")
        XCTAssertNil(sceneName("nope"))
    }

    private func scene(fit: UiFit, shapes: [UiShape] = []) -> UiScene {
        UiScene(key: "p/s@1", width: 100, height: 50, fit: fit, shapes: shapes)
    }

    func testScenesFitTheirBox() throws {
        let contain = try XCTUnwrap(VectorFrame.fit(scene(fit: .contain), in: CGSize(width: 200, height: 200)))
        XCTAssertEqual(contain.sx, 2)
        XCTAssertEqual(contain.unit, 2)
        XCTAssertEqual(contain.origin, CGPoint(x: 0, y: 50))
        let stretch = try XCTUnwrap(VectorFrame.fit(scene(fit: .stretch), in: CGSize(width: 200, height: 200)))
        XCTAssertEqual(stretch.sy, 4)
        XCTAssertEqual(stretch.unit, 1, "strokes and text stay in points")
        XCTAssertNil(VectorFrame.fit(scene(fit: .contain), in: .zero))
    }

    func testZoomKeepsThePointUnderTheFingers() throws {
        let frame = try XCTUnwrap(VectorFrame.fit(scene(fit: .contain), in: CGSize(width: 200, height: 100)))
        let at = CGPoint(x: 150, y: 30)
        let before = CGPoint(x: (at.x - frame.origin.x) / frame.sx, y: (at.y - frame.origin.y) / frame.sy)
        let zoomed = VectorView().zoomed(by: 2, atX: at.x, y: at.y, origin: frame.origin)
        let f = frame.viewed(zoomed)
        XCTAssertEqual(f.x(Float(before.x)), at.x, accuracy: 0.001)
        XCTAssertEqual(f.y(Float(before.y)), at.y, accuracy: 0.001)
        XCTAssertEqual(VectorView().zoomed(by: 100, atX: 0, y: 0, origin: .zero).zoom, vectorMaxZoom)
        XCTAssertEqual(zoomed.clamped(box: CGSize(width: 200, height: 100), fitted: frame, scene: scene(fit: .contain)).zoom, 2)
    }

    func testTheTopmostHotspotWinsAndSmallOnesAreReachable() throws {
        let shapes: [UiShape] = [
            .hotspot(x: 0, y: 0, w: 50, h: 50, radius: 0, action: "under", tooltip: ""),
            .hotspot(x: 10, y: 10, w: 10, h: 10, radius: 0, action: "over", tooltip: ""),
            .hotspot(x: 80, y: 20, w: 2, h: 2, radius: 0, action: "", tooltip: "dot"),
        ]
        let frame = try XCTUnwrap(VectorFrame.fit(scene(fit: .contain), in: CGSize(width: 100, height: 50)))
        XCTAssertEqual(hitTestHotspot(shapes, frame, CGPoint(x: 15, y: 15), pad: 6)?.action, "over")
        XCTAssertEqual(hitTestHotspot(shapes, frame, CGPoint(x: 40, y: 40), pad: 6)?.action, "under")
        XCTAssertEqual(hitTestHotspot(shapes, frame, CGPoint(x: 85, y: 24), pad: 6)?.tooltip, "dot")
        XCTAssertNil(hitTestHotspot(shapes, frame, CGPoint(x: 85, y: 24), pad: 0))
    }

    func testArrowheadsPointAlongTheLastSegment() throws {
        let frame = VectorFrame(origin: .zero, sx: 1, sy: 1, unit: 1, contain: true)
        let head = try XCTUnwrap(
            arrowHead(start: .zero, segments: [.lineTo(x: 100, y: 0)], frame: frame, strokeWidth: 2))
        XCTAssertEqual(head.tip, CGPoint(x: 100, y: 0))
        XCTAssertEqual(head.left.x, 100 - 12, accuracy: 0.001)
        XCTAssertEqual(head.pull.dx, 12 * 0.6, accuracy: 0.001)
        XCTAssertNil(arrowHead(start: .zero, segments: [.lineTo(x: 0, y: 0)], frame: frame, strokeWidth: 2))
    }

    func testCssGradientAngles() {
        let (start, end) = cssGradientPoints(angle: 90, size: CGSize(width: 200, height: 100))
        XCTAssertEqual(start.x, 0, accuracy: 0.001)
        XCTAssertEqual(end.x, 1, accuracy: 0.001)
        XCTAssertEqual(start.y, 0.5, accuracy: 0.001)
        let (top, bottom) = cssGradientPoints(angle: 180, size: CGSize(width: 200, height: 100))
        XCTAssertEqual(top.y, 0, accuracy: 0.001)
        XCTAssertEqual(bottom.y, 1, accuracy: 0.001)
    }

    func testThemeTokensAreRgbaAndComplete() {
        let dark = pluginThemeTokens(.dark)
        let light = pluginThemeTokens(.light)
        XCTAssertEqual(dark["app-bg"], 0x0E0E_10FF)
        XCTAssertEqual(light["accent"], 0x8B6B_3DFF)
        XCTAssertEqual(dark["accent-soft"], 0xD8BC_8C2A)
        XCTAssertEqual(dark["ansi-15"], 0xfafa_faff)
        for name in ["code-bg", "series-8", "syntax-keyword", "diff-add-bg", "text-faint", "ansi-0"] {
            XCTAssertNotNil(dark[name], name)
            XCTAssertNotNil(light[name], name)
        }
        XCTAssertEqual(dark.count, light.count)
    }

    // MARK: Review fixes

    func testAPinnedHotspotOfAShrunkenSceneIsGone() throws {
        let frame = VectorFrame(origin: .zero, sx: 1, sy: 1, unit: 1, contain: true)
        let before = scene(fit: .contain, shapes: [
            .rect(x: 0, y: 0, w: 10, h: 10, radius: 0, paint: UiPaint(fill: nil, stroke: nil, strokeWidth: 0, dash: nil)),
            .hotspot(x: 0, y: 0, w: 10, h: 10, radius: 0, action: "", tooltip: "pinned"),
        ])
        XCTAssertEqual(hotspot(at: 1, of: before, in: frame)?.tooltip, "pinned")
        // The plugin redrew it with fewer shapes: the pinned index is past the end.
        let after = scene(fit: .contain, shapes: [.hotspot(x: 0, y: 0, w: 5, h: 5, radius: 0, action: "", tooltip: "x")])
        XCTAssertNil(hotspot(at: 1, of: after, in: frame))
        XCTAssertNil(hotspot(at: -1, of: after, in: frame))
        XCTAssertNil(hotspot(at: 0, of: before, in: frame), "not a hotspot")
    }

    private func listTree(rev: UInt64, items: [String]) -> RTree {
        RTree(
            UiTree(
                view: 1, rev: rev, root: 0,
                nodes: [
                    node("root", children: [1]),
                    node("list", .lazyList(id: "issues", items: items, followTail: false)),
                ]),
            previous: nil)
    }

    func testAListRowsTooltipStillShowsAfterTheTreeChanges() {
        let machine = Machine(owner: NoOwner(), deviceName: "test", saved: nil)
        defer { machine.dispose() }
        let ctx = TreeContext(machine: machine, store: machine.plugins, view: 1)
        let key = "row:issues:F-1@1/at:0"
        ctx.treeChanged(listTree(rev: 1, items: ["F-1@1", "F-2@1"]))
        let state = ctx.state(key)
        // Another tree, the row still listed: the same state, and a long
        // press shows its tooltip on it (the node observes that object).
        ctx.treeChanged(listTree(rev: 2, items: ["F-0@1", "F-1@1", "F-2@1"]))
        XCTAssertTrue(ctx.state(key) === state, "a listed row's state was dropped")
        ctx.longPress(key, nil, tooltip: "Signup form")
        XCTAssertEqual(state.tooltip, "Signup form")
        state.tooltip = nil
        // The row gone from the list: its state goes.
        ctx.treeChanged(listTree(rev: 3, items: ["F-2@1"]))
        XCTAssertFalse(ctx.state(key) === state, "a gone row's state was kept")
    }

    func testRowStatesOfListsKeyedByPathAreKept() {
        let machine = Machine(owner: NoOwner(), deviceName: "test", saved: nil)
        defer { machine.dispose() }
        let ctx = TreeContext(machine: machine, store: machine.plugins, view: 1)
        func tree(_ rev: UInt64, _ items: [String]) -> RTree {
            RTree(
                UiTree(
                    view: 1, rev: rev, root: 0,
                    nodes: [
                        node("root", children: [1]),
                        node("files", .lazyList(id: "changes/staged", items: items, followTail: false)),
                    ]),
                previous: nil)
        }
        // A "/" in the list id and in the row key, and in the node's own key.
        let key = "row:changes/staged:src/main.rs@3/id:open/menu"
        ctx.treeChanged(tree(1, ["src/main.rs@3"]))
        let state = ctx.state(key)
        ctx.treeChanged(tree(2, ["src/lib.rs@1", "src/main.rs@3"]))
        XCTAssertTrue(ctx.state(key) === state, "a path-keyed row lost its state")
        ctx.treeChanged(tree(3, ["src/lib.rs@1"]))
        XCTAssertFalse(ctx.state(key) === state, "a gone path-keyed row kept its state")
    }

    func testAMenuOpeningOnARowKeepsItsInputsText() throws {
        let machine = Machine(owner: NoOwner(), deviceName: "test", saved: nil)
        defer { machine.dispose() }
        let input = UiKind.textInput(id: "filter", value: "", placeholder: "Filter", maxLines: 1, multiline: false)
        func rowTree(rev: UInt64, menu: Bool) -> UiTree {
            var nodes = [
                node("root", children: [1]),
                node("row", children: menu ? [2, 3, 4] : [2, 3]),
                node("input", input),
                node("sort", .text(content: "Sort", selectable: false), tap: "sort"),
            ]
            if menu {
                nodes.append(node("menu", .overlay(anchor: .belowRight, anchorNode: 1, dismiss: "close"), children: [5]))
                nodes.append(node("newest", .text(content: "Newest", selectable: false), tap: "sort:newest"))
            }
            return UiTree(view: 1, rev: rev, root: 0, nodes: nodes)
        }
        let holder = TreeHolder(RTree(rowTree(rev: 1, menu: false), previous: nil))
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene, "no window scene")
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 600)
        window.windowLevel = .alert + 1
        window.rootViewController = UIHostingController(rootView: TreeHolderView(holder: holder, machine: machine))
        window.makeKeyAndVisible()
        defer {
            window.rootViewController?.dismiss(animated: false)
            window.isHidden = true
        }
        XCTAssertTrue(waitUntil { window.textFields.first != nil }, "no text field")
        let field = try XCTUnwrap(window.textFields.first, "no text field")
        field.becomeFirstResponder()
        XCTAssertTrue(waitUntil { field.isFirstResponder }, "text field didn't focus")
        field.insertText("abc")
        XCTAssertTrue(waitUntil { field.text == "abc" }, "text field didn't take typed text")
        // The menu opens on the input's row: the row's subtree keeps its
        // identity, so the field (its text, not yet sent) stays. Open it
        // immediately rather than sleeping 300 ms: PluginTextInput debounces
        // sends at 300 ms, and with no host echoing the text back, a new rev
        // after a send would be adopted as a plugin reset.
        holder.tree = RTree(rowTree(rev: 2, menu: true), previous: holder.tree)
        XCTAssertTrue(
            waitUntil { window.rootViewController?.presentedViewController != nil },
            "the menu didn't open")
        let after = try XCTUnwrap(window.textFields.first, "the text field went")
        XCTAssertTrue(after === field, "the field was made again")
        XCTAssertEqual(after.text, "abc")
    }

    func testALinksPanelMountsInTheProjectOnScreenWhenItServesIt() {
        let notes = PanelInfo(show: "panel:p/notes", title: "Notes", plugin: "p", project: nil, scope: .project, icon: nil)
        let tasks = PanelInfo(
            show: "panel:p/tasks", title: "Tasks", plugin: "p", project: "/repo/hali", scope: .project, icon: nil)
        let projects = ["/repo/other", "/repo/hali", "/repo/hali/sub"]
        // Every project's: the one on screen, else the Mac's first.
        XCTAssertEqual(linkPanelProject(notes, here: "/repo/other", projects: projects), "/repo/other")
        XCTAssertEqual(linkPanelProject(notes, here: nil, projects: projects), "/repo/other")
        // A scoped plugin's: only its repo, or a folder in it.
        XCTAssertEqual(linkPanelProject(tasks, here: "/repo/hali/sub", projects: projects), "/repo/hali/sub")
        XCTAssertEqual(linkPanelProject(tasks, here: "/repo/other", projects: projects), "/repo/hali")
        XCTAssertNil(linkPanelProject(tasks, here: "/repo/halibut", projects: ["/repo/halibut"]))
        // An app panel takes none.
        let app = PanelInfo(show: "panel:p/usage", title: "Usage", plugin: "p", project: nil, scope: .app, icon: nil)
        XCTAssertNil(linkPanelProject(app, here: "/repo/other", projects: projects))
    }

    /// Pumps the main run loop until `condition` holds or `timeout` elapses.
    private func waitUntil(timeout: TimeInterval = 5, _ condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        return condition()
    }
}

private final class NoOwner: MachineOwner {
    func paired(_ machine: Machine, pairing: Pairing) {}
    func pathsChanged(_ machine: Machine, paths: MacPaths) {}
    func unpair(_ machine: Machine) {}
}

@MainActor
@Observable
private final class TreeHolder {
    var tree: RTree
    init(_ tree: RTree) { self.tree = tree }
}

private struct TreeHolderView: View {
    let holder: TreeHolder
    let machine: Machine

    var body: some View {
        PluginViewTree(tree: holder.tree, machine: machine)
    }
}

private extension UIView {
    /// The text fields in this view and below, in order.
    var textFields: [UITextField] {
        ((self as? UITextField).map { [$0] } ?? []) + subviews.flatMap(\.textFields)
    }
}
