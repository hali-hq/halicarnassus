import SwiftUI

// Plugin vector scenes (diagrams, charts, icons) on a SwiftUI `Canvas`
// (Android's `VectorSceneCanvas.kt`, the Mac's `src/plugins/vector.rs`):
// paths, rects and circles in order, then texts, then the hotspot being
// pressed. Zoom and pan go into the frame the scene is drawn through, not a
// bitmap's scale, so lines and text stay sharp at 8×.

let vectorMinZoom: CGFloat = 1
let vectorMaxZoom: CGFloat = 8
let vectorDoubleTapZoom: CGFloat = 2.5
private let vectorLineHeight: CGFloat = 1.25

/// Zoom and pan over a scene's fitted frame.
struct VectorView: Equatable {
    var zoom: CGFloat = 1
    var panX: CGFloat = 0
    var panY: CGFloat = 0

    var isDefault: Bool { abs(zoom - 1) < 0.01 && abs(panX) < 1 && abs(panY) < 1 }

    /// Zoom by `factor` around the point (`x`, `y`), which stays put.
    func zoomed(by factor: CGFloat, atX x: CGFloat, y: CGFloat, origin: CGPoint) -> VectorView {
        guard factor.isFinite, factor > 0, x.isFinite, y.isFinite else { return self }
        let next = min(max(zoom * factor, vectorMinZoom), vectorMaxZoom)
        let k = next / zoom
        let relX = x - origin.x
        let relY = y - origin.y
        return VectorView(zoom: next, panX: relX - (relX - panX) * k, panY: relY - (relY - panY) * k)
    }

    func panned(dx: CGFloat, dy: CGFloat) -> VectorView {
        guard dx.isFinite, dy.isFinite else { return self }
        return VectorView(zoom: zoom, panX: panX + dx, panY: panY + dy)
    }

    /// Kept so the scene can't be dragged off screen.
    func clamped(box: CGSize, fitted: VectorFrame, scene: UiScene) -> VectorView {
        guard zoom > 1.001 else { return VectorView() }
        let drawnW = CGFloat(scene.width) * fitted.sx * zoom
        let drawnH = CGFloat(scene.height) * fitted.sy * zoom
        let marginX = box.width * 0.25
        let marginY = box.height * 0.25
        let minX = marginX - fitted.origin.x - drawnW
        let maxX = box.width - marginX - fitted.origin.x
        let minY = marginY - fitted.origin.y - drawnH
        let maxY = box.height - marginY - fitted.origin.y
        return VectorView(
            zoom: zoom, panX: min(max(panX, min(minX, maxX)), max(minX, maxX)),
            panY: min(max(panY, min(minY, maxY)), max(minY, maxY)))
    }
}

/// Scene coordinates to the canvas's points. `unit` is points per size
/// unit (stroke widths, radii, text): 1 in a stretched scene, the scale in
/// a contained one.
struct VectorFrame: Equatable {
    var origin: CGPoint
    var sx: CGFloat
    var sy: CGFloat
    var unit: CGFloat
    var contain: Bool

    func x(_ x: Float) -> CGFloat { origin.x + CGFloat(x) * sx }
    func y(_ y: Float) -> CGFloat { origin.y + CGFloat(y) * sy }
    func point(_ x: Float, _ y: Float) -> CGPoint { CGPoint(x: self.x(x), y: self.y(y)) }

    func viewed(_ view: VectorView) -> VectorFrame {
        VectorFrame(
            origin: CGPoint(x: origin.x + view.panX, y: origin.y + view.panY), sx: sx * view.zoom,
            sy: sy * view.zoom, unit: contain ? unit * view.zoom : unit, contain: contain)
    }

    static func fit(_ scene: UiScene, in box: CGSize) -> VectorFrame? {
        let w = CGFloat(scene.width)
        let h = CGFloat(scene.height)
        guard w.isFinite, w > 0, h.isFinite, h > 0, box.width.isFinite, box.width > 0, box.height.isFinite,
            box.height > 0
        else { return nil }
        let sx = box.width / w
        let sy = box.height / h
        switch scene.fit {
        case .stretch:
            return VectorFrame(origin: .zero, sx: sx, sy: sy, unit: 1, contain: false)
        case .contain:
            let s = min(sx, sy)
            return VectorFrame(
                origin: CGPoint(x: (box.width - w * s) / 2, y: (box.height - h * s) / 2), sx: s, sy: s, unit: s,
                contain: true)
        }
    }
}

/// A hotspot where it's drawn.
struct PlacedHotspot: Equatable {
    var index: Int
    var rect: CGRect
    var radius: CGFloat
    var action: String
    var tooltip: String
}

func placeHotspot(_ index: Int, _ shape: UiShape, _ frame: VectorFrame) -> PlacedHotspot? {
    guard case .hotspot(let x, let y, let w, let h, let radius, let action, let tooltip) = shape else { return nil }
    let a = frame.point(x, y)
    let b = frame.point(x + w, y + h)
    guard a.x.isFinite, a.y.isFinite, b.x.isFinite, b.y.isFinite else { return nil }
    let rect = CGRect(x: min(a.x, b.x), y: min(a.y, b.y), width: abs(b.x - a.x), height: abs(b.y - a.y))
    return PlacedHotspot(
        index: index, rect: rect, radius: max(CGFloat(radius) * frame.unit, 0), action: action, tooltip: tooltip)
}

/// Hotspot `index` of `scene`, if it still is one: a scene's new version
/// can have fewer shapes than the one a tap pinned.
func hotspot(at index: Int, of scene: UiScene, in frame: VectorFrame) -> PlacedHotspot? {
    guard scene.shapes.indices.contains(index) else { return nil }
    return placeHotspot(index, scene.shapes[index], frame)
}

/// The topmost hotspot at `point`; else the nearest whose box, grown by
/// `pad`, holds it, so small chart points can be tapped.
func hitTestHotspot(_ shapes: [UiShape], _ frame: VectorFrame, _ point: CGPoint, pad: CGFloat) -> PlacedHotspot? {
    let spots = shapes.indices.reversed().compactMap { placeHotspot($0, shapes[$0], frame) }
    if let hit = spots.first(where: { $0.rect.contains(point) }) { return hit }
    guard pad > 0 else { return nil }
    return
        spots
        .filter { $0.rect.insetBy(dx: -pad, dy: -pad).contains(point) }
        .min { hypot(point.x - $0.rect.midX, point.y - $0.rect.midY) < hypot(point.x - $1.rect.midX, point.y - $1.rect.midY) }
}

/// An arrowhead at the end of an open path, and how far to pull the line
/// back so its cap hides inside it (`vector.rs::arrowhead`).
struct ArrowHead {
    var tip: CGPoint
    var left: CGPoint
    var right: CGPoint
    var pull: CGVector
}

func arrowHead(start: CGPoint, segments: [UiSegment], frame: VectorFrame, strokeWidth: CGFloat) -> ArrowHead? {
    guard let last = segments.last else { return nil }
    let prev: CGPoint = {
        guard segments.count > 1 else { return start }
        switch segments[segments.count - 2] {
        case .lineTo(let x, let y), .cubicTo(_, _, _, _, let x, let y): return frame.point(x, y)
        }
    }()
    let tip: CGPoint
    let candidates: [CGPoint]
    switch last {
    case .lineTo(let x, let y):
        tip = frame.point(x, y)
        candidates = [prev]
    case .cubicTo(let x1, let y1, let x2, let y2, let x, let y):
        tip = frame.point(x, y)
        candidates = [frame.point(x2, y2), frame.point(x1, y1), prev]
    }
    guard
        let back = candidates.lazy.map({ CGVector(dx: tip.x - $0.x, dy: tip.y - $0.y) })
            .first(where: { hypot($0.dx, $0.dy) > 1e-3 })
    else { return nil }
    let len = hypot(back.dx, back.dy)
    let dir = CGVector(dx: back.dx / len, dy: back.dy / len)
    let length = 4.5 * strokeWidth + 3
    let half = 2 * strokeWidth + 1.5
    let base = CGPoint(x: tip.x - dir.dx * length, y: tip.y - dir.dy * length)
    let norm = CGVector(dx: -dir.dy * half, dy: dir.dx * half)
    return ArrowHead(
        tip: tip, left: CGPoint(x: base.x + norm.dx, y: base.y + norm.dy),
        right: CGPoint(x: base.x - norm.dx, y: base.y - norm.dy),
        pull: CGVector(dx: dir.dx * length * 0.6, dy: dir.dy * length * 0.6))
}

/// Paints `scene` through `frame` into `ctx`.
func drawScene(
    _ scene: UiScene, frame f: VectorFrame, tint: Color, in ctx: inout GraphicsContext, size: CGSize,
    highlight: PlacedHotspot?, accent: Color
) {
    func color(_ c: UiColor) -> Color {
        switch c {
        case .rgba(let rgba): Color(rgba: rgba)
        case .current(let alpha): tint.opacity(Double(min(max(alpha, 0), 1)))
        }
    }
    func stroke(_ paint: UiPaint, roundOpen: Bool) -> (Color, StrokeStyle)? {
        guard let c = paint.stroke else { return nil }
        let width = CGFloat(paint.strokeWidth) * f.unit
        guard width.isFinite, width > 0 else { return nil }
        var dash: [CGFloat] = []
        if let d = paint.dash {
            let on = CGFloat(d.on) * f.unit
            let off = CGFloat(d.off) * f.unit
            if on.isFinite, off.isFinite, on > 0, off > 0 { dash = [on, off] }
        }
        let round = roundOpen && dash.isEmpty
        return (
            color(c),
            StrokeStyle(lineWidth: width, lineCap: round ? .round : .butt, lineJoin: round ? .round : .miter, dash: dash)
        )
    }

    for shape in scene.shapes {
        switch shape {
        case .path(let x, let y, let segments, let closed, let arrow, let paint):
            let start = f.point(x, y)
            guard start.x.isFinite, start.y.isFinite else { continue }
            let strokeInfo = stroke(paint, roundOpen: !closed && paint.dash == nil)
            let head =
                !closed && arrow
                ? strokeInfo.flatMap { arrowHead(start: start, segments: segments, frame: f, strokeWidth: $0.1.lineWidth) }
                : nil
            var path = Path()
            path.move(to: start)
            var finite = true
            for (i, seg) in segments.enumerated() {
                let pull = i == segments.count - 1 ? head?.pull ?? .zero : .zero
                switch seg {
                case .lineTo(let x, let y):
                    let p = f.point(x, y)
                    path.addLine(to: CGPoint(x: p.x - pull.dx, y: p.y - pull.dy))
                case .cubicTo(let x1, let y1, let x2, let y2, let x, let y):
                    let c2 = f.point(x2, y2)
                    let p = f.point(x, y)
                    path.addCurve(
                        to: CGPoint(x: p.x - pull.dx, y: p.y - pull.dy), control1: f.point(x1, y1),
                        control2: CGPoint(x: c2.x - pull.dx, y: c2.y - pull.dy))
                }
            }
            finite = !path.boundingRect.isNull && path.boundingRect.width.isFinite
            guard finite else { continue }
            if closed {
                path.closeSubpath()
                if let fill = paint.fill { ctx.fill(path, with: .color(color(fill))) }
            }
            if let (c, style) = strokeInfo {
                ctx.stroke(path, with: .color(c), style: style)
                if let head {
                    var tri = Path()
                    tri.move(to: head.tip)
                    tri.addLine(to: head.left)
                    tri.addLine(to: head.right)
                    tri.closeSubpath()
                    ctx.fill(tri, with: .color(c))
                }
            }
        case .rect(let x, let y, let w, let h, let radius, let paint):
            let a = f.point(x, y)
            let b = f.point(x + w, y + h)
            guard a.x.isFinite, a.y.isFinite, b.x.isFinite, b.y.isFinite else { continue }
            let rect = CGRect(x: min(a.x, b.x), y: min(a.y, b.y), width: abs(b.x - a.x), height: abs(b.y - a.y))
            let r = min(max(CGFloat(radius) * f.unit, 0), min(rect.width, rect.height) / 2)
            let path = Path(roundedRect: rect, cornerRadius: r)
            if let fill = paint.fill { ctx.fill(path, with: .color(color(fill))) }
            if let (c, style) = stroke(paint, roundOpen: false) { ctx.stroke(path, with: .color(c), style: style) }
        case .circle(let x, let y, let radius, let paint):
            let center = f.point(x, y)
            let r = CGFloat(radius) * f.unit
            guard center.x.isFinite, center.y.isFinite, r.isFinite, r > 0 else { continue }
            let path = Path(ellipseIn: CGRect(x: center.x - r, y: center.y - r, width: r * 2, height: r * 2))
            if let fill = paint.fill { ctx.fill(path, with: .color(color(fill))) }
            if let (c, style) = stroke(paint, roundOpen: false) { ctx.stroke(path, with: .color(c), style: style) }
        case .text, .hotspot:
            break
        }
    }

    for shape in scene.shapes {
        guard case .text(let x, let y, let content, let textSize, let c, let weight, let mono, let align) = shape,
            !content.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else { continue }
        let sizePt = CGFloat(textSize) * f.unit
        guard sizePt.isFinite, sizePt >= 2 else { continue }
        let anchorPoint = f.point(x, y)
        guard anchorPoint.x.isFinite, anchorPoint.y.isFinite else { continue }
        let lines = content.split(separator: "\n", omittingEmptySubsequences: false)
        let lineH = sizePt * vectorLineHeight
        let top = anchorPoint.y - lineH * CGFloat(lines.count) / 2
        guard top <= size.height, top + lineH * CGFloat(lines.count) >= 0 else { continue }
        let font = Font.system(
            size: min(sizePt, 256 * max(f.unit, 1)), weight: weight.fontWeight, design: mono ? .monospaced : .default)
        let anchor: UnitPoint =
            switch align {
            case .start: .leading
            case .center: .center
            case .end: .trailing
            }
        for (i, line) in lines.enumerated() where !line.isEmpty {
            let text = ctx.resolve(Text(String(line)).font(font).foregroundColor(color(c)))
            ctx.draw(text, at: CGPoint(x: anchorPoint.x, y: top + (CGFloat(i) + 0.5) * lineH), anchor: anchor)
        }
    }

    if let spot = highlight {
        let r = min(spot.radius, min(spot.rect.width, spot.rect.height) / 2)
        let path = Path(roundedRect: spot.rect, cornerRadius: r)
        ctx.fill(path, with: .color(accent.opacity(0.12)))
        ctx.stroke(path, with: .color(accent), lineWidth: 1.5)
    }
}

extension UiWeight {
    var fontWeight: Font.Weight {
        switch self {
        case .light: .light
        case .normal: .regular
        case .medium: .medium
        case .semibold: .semibold
        case .bold: .bold
        }
    }
}

/// A scene drawn in its box: hotspots fire their action on a tap (or show
/// their tooltip), `onTapBackground` takes a tap elsewhere (open it full
/// screen), and with `panZoom` it pinches, drags and double-taps to zoom.
/// Idle, it draws nothing: the canvas redraws only when the scene, its
/// size, the zoom or the highlight change.
struct SceneCanvas: View {
    let scene: UiScene
    var tint: Color = HalColors.text
    var view: VectorView = VectorView()
    var panZoom = false
    var onViewChange: ((VectorView) -> Void)?
    var onHotspotAction: ((String) -> Void)?
    var onTapBackground: (() -> Void)?
    var interactive = true

    @State private var box: CGSize = .zero
    @State private var pinned: Int?
    @State private var flash: Int?
    /// The view as the gestures have made it so far: both apply their
    /// change since their own last event to it, so a pinch and a pan firing
    /// for the same touch add up (the `view` prop lags until the next body).
    @State private var live = LiveView()
    /// Each gesture's value at its last event; reset when it ends or is
    /// cancelled (a mask flipping mid-gesture cancels without `onEnded`).
    @GestureState private var lastMagnification: CGFloat?
    @GestureState private var lastPan: CGSize?

    var body: some View {
        let hasHotspots = scene.shapes.contains { if case .hotspot = $0 { true } else { false } }
        let fitted = VectorFrame.fit(scene, in: box)
        let active = fitted?.viewed(view)
        let highlightIndex = flash ?? pinned
        let canvas = Canvas { ctx, size in
            guard let f = VectorFrame.fit(scene, in: size)?.viewed(view) else { return }
            ctx.clip(to: Path(CGRect(origin: .zero, size: size)))
            drawScene(
                scene, frame: f, tint: tint, in: &ctx, size: size,
                highlight: highlightIndex.flatMap { hotspot(at: $0, of: scene, in: f) }, accent: HalColors.accent)
        }
        .onGeometryChange(for: CGSize.self, of: { $0.size }, action: { box = $0 })
        .overlay(alignment: .topLeading) {
            if let pinnedSpot = pinned.flatMap({ i in active.flatMap { hotspot(at: i, of: scene, in: $0) } }),
                !pinnedSpot.tooltip.isEmpty
            {
                HotspotCallout(spot: pinnedSpot, box: box)
            }
        }
        // A new version of the scene: its shapes are others.
        .onChange(of: scene.key) { _, _ in
            pinned = nil
            flash = nil
        }
        // Neither gesture going: the next starts from the view as it is then
        // (a double tap or Fit may have changed it).
        .onChange(of: lastMagnification == nil && lastPan == nil) { _, idle in
            if idle { live.view = nil }
        }
        .task(id: flash) {
            guard flash != nil else { return }
            try? await Task.sleep(for: .milliseconds(220))
            flash = nil
        }
        if interactive && (panZoom || hasHotspots || onTapBackground != nil) {
            canvas
                .contentShape(Rectangle())
                .gesture(tapGesture(active: active, fitted: fitted), including: .all)
                // `.subviews` turns a gesture off: only zoomable scenes pinch,
                // and only zoomed ones pan (else the drag scrolls the page).
                .simultaneousGesture(zoomGesture(fitted: fitted), including: panZoom ? .all : .subviews)
                .simultaneousGesture(
                    panGesture(fitted: fitted), including: panZoom && view.zoom > 1.001 ? .all : .subviews)
        } else {
            canvas
        }
    }

    private func tapGesture(active: VectorFrame?, fitted: VectorFrame?) -> some Gesture {
        let double = SpatialTapGesture(count: 2).onEnded { value in
            guard panZoom, let onViewChange, let fitted else { return }
            if view.zoom > 1.05 {
                onViewChange(VectorView())
            } else {
                onViewChange(
                    VectorView().zoomed(by: vectorDoubleTapZoom, atX: value.location.x, y: value.location.y, origin: fitted.origin)
                        .clamped(box: box, fitted: fitted, scene: scene))
            }
        }
        let single = SpatialTapGesture().onEnded { value in
            let spot = active.flatMap { hitTestHotspot(scene.shapes, $0, value.location, pad: 6) }
            if let spot, !spot.action.isEmpty {
                Haptics.click()
                pinned = nil
                flash = spot.index
                onHotspotAction?(spot.action)
            } else if let spot, !spot.tooltip.isEmpty {
                Haptics.click()
                pinned = pinned == spot.index ? nil : spot.index
            } else if pinned != nil {
                pinned = nil
            } else {
                onTapBackground?()
            }
        }
        // Only a zoomable scene waits to see whether a tap is a double one.
        return panZoom ? AnyGesture(double.exclusively(before: single).map { _ in () }) : AnyGesture(single.map { _ in () })
    }

    private func zoomGesture(fitted: VectorFrame?) -> some Gesture {
        MagnifyGesture()
            .updating($lastMagnification) { value, last, _ in
                let factor = value.magnification / (last ?? 1)
                last = value.magnification
                change(fitted) {
                    $0.zoomed(by: factor, atX: value.startLocation.x, y: value.startLocation.y, origin: $1.origin)
                }
            }
    }

    private func panGesture(fitted: VectorFrame?) -> some Gesture {
        DragGesture(minimumDistance: 4)
            .updating($lastPan) { value, last, _ in
                let previous = last ?? .zero
                last = value.translation
                change(fitted) { view, _ in
                    view.panned(dx: value.translation.width - previous.width, dy: value.translation.height - previous.height)
                }
            }
    }

    /// Applies a gesture's step to the live view and reports it.
    private func change(_ fitted: VectorFrame?, _ step: (VectorView, VectorFrame) -> VectorView) {
        guard let fitted, let onViewChange else { return }
        let next = step(live.view ?? view, fitted).clamped(box: box, fitted: fitted, scene: scene)
        live.view = next
        onViewChange(next)
    }
}

/// The view a pinch and a pan are changing, between their events.
final class LiveView {
    var view: VectorView?
}

/// A hotspot's tooltip over it (below when there's no room), inside the box.
private struct HotspotCallout: View {
    let spot: PlacedHotspot
    let box: CGSize
    @State private var size: CGSize = .zero

    var body: some View {
        let margin: CGFloat = 8
        let maxX = max(box.width - size.width - margin, 0)
        let x = min(max(spot.rect.midX - size.width / 2, min(margin, maxX)), maxX)
        let above = spot.rect.minY - size.height - margin
        let y = above >= margin ? above : min(max(spot.rect.maxY + margin, 0), max(box.height - size.height - margin, 0))
        Text(spot.tooltip)
            .font(.caption)
            .foregroundStyle(HalColors.text)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .frame(maxWidth: 260, alignment: .leading)
            .fixedSize(horizontal: false, vertical: true)
            .background(HalColors.menuBg, in: RoundedRectangle(cornerRadius: HalRadii.item))
            .overlay(RoundedRectangle(cornerRadius: HalRadii.item).strokeBorder(HalColors.borderStrong))
            .onGeometryChange(for: CGSize.self, of: { $0.size }, action: { size = $0 })
            .offset(x: x, y: y)
            .allowsHitTesting(false)
            .accessibilityIdentifier("vector.tooltip")
    }
}

/// Light taps of feedback, as Android's `HalHaptics`.
@MainActor
enum Haptics {
    static func click() { UIImpactFeedbackGenerator(style: .soft).impactOccurred() }
    static func confirm() { UINotificationFeedbackGenerator().notificationOccurred(.success) }
    static func longPress() { UIImpactFeedbackGenerator(style: .medium).impactOccurred() }
    static func reject() { UIImpactFeedbackGenerator(style: .rigid).impactOccurred() }
}
