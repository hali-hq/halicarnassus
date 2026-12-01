import SwiftUI

// The flex box plugin trees lay out with (Android's `UiFlexLayout.kt`, as a
// SwiftUI `Layout`): a row or a column with `gap`, `grow`, `shrink` (a
// `shrink == 0` child keeps its size when the line overflows), `justify`
// (keeping `gap` as the least space for Between and Around), `align_items`
// and `align_self` (Stretch and Baseline too), fractions of the box,
// `position: absolute` children placed by their insets over the others, and
// wrapping into lines.

enum FlexAlign: Equatable { case start, center, end, stretch, baseline }
enum FlexJustify: Equatable { case start, center, end, between, around }

/// Absolute insets in points; nil sides are free.
struct FlexInsets: Equatable {
    var top: CGFloat?
    var right: CGFloat?
    var bottom: CGFloat?
    var left: CGFloat?
}

/// What a child tells the flex box it's in.
struct FlexChildData: Equatable {
    var grow: CGFloat = 0
    var shrink: CGFloat = 1
    var alignSelf: FlexAlign?
    var absolute: FlexInsets?
    /// Its width and height as fractions of the box (`w_full`, `w_1_2`).
    var widthFraction: CGFloat?
    var heightFraction: CGFloat?
    /// It scrolls or clips what overflows: it may shrink below its content
    /// (CSS's `min-height: auto` keeps other children at their content's).
    var clips = false
}

struct FlexChildKey: LayoutValueKey {
    static let defaultValue = FlexChildData()
}

struct UiFlexLayout: Layout {
    var row: Bool
    var gap: CGFloat = 0
    var alignItems: FlexAlign = .stretch
    var justify: FlexJustify = .start
    var wrap = false
    /// Take the whole proposed width (or height) when there is one: the box
    /// is stretched by its parent, or `w_full`.
    var fillWidth = false
    var fillHeight = false

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        arrange(proposal, subviews).size
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let arranged = arrange(ProposedViewSize(bounds.size), subviews)
        for (index, item) in arranged.items.enumerated() {
            guard let item else { continue }
            subviews[index].place(
                at: CGPoint(x: bounds.minX + item.frame.minX, y: bounds.minY + item.frame.minY),
                anchor: .topLeading, proposal: item.proposal)
        }
    }

    private struct Item {
        var frame: CGRect
        var proposal: ProposedViewSize
    }

    private struct Arranged {
        var size: CGSize
        var items: [Item?]
    }

    // Axis helpers: main runs along the row (x) or column (y).
    private func size(main: CGFloat?, cross: CGFloat?) -> ProposedViewSize {
        row ? ProposedViewSize(width: main, height: cross) : ProposedViewSize(width: cross, height: main)
    }

    private func main(_ size: CGSize) -> CGFloat { row ? size.width : size.height }
    private func cross(_ size: CGSize) -> CGFloat { row ? size.height : size.width }

    private func finite(_ value: CGFloat?) -> CGFloat? {
        guard let value, value.isFinite else { return nil }
        return value
    }

    private func arrange(_ proposal: ProposedViewSize, _ subviews: Subviews) -> Arranged {
        let mainMax = finite(row ? proposal.width : proposal.height)
        let crossMax = finite(row ? proposal.height : proposal.width)
        let fillMain = row ? fillWidth : fillHeight
        let fillCross = row ? fillHeight : fillWidth
        let datas = subviews.map { $0[FlexChildKey.self] }
        let flow = datas.indices.filter { datas[$0].absolute == nil }
        var items = [Item?](repeating: nil, count: subviews.count)

        // A child's main and cross sizes fixed by fractions of the box.
        func fractions(_ data: FlexChildData) -> (main: CGFloat?, cross: CGFloat?) {
            let w = data.widthFraction.flatMap { f in (row ? mainMax : crossMax).map { $0 * min(max(f, 0), 1) } }
            let h = data.heightFraction.flatMap { f in (row ? crossMax : mainMax).map { $0 * min(max(f, 0), 1) } }
            return row ? (w, h) : (h, w)
        }

        if wrap {
            return wrapped(flow: flow, subviews: subviews, datas: datas, mainMax: mainMax, crossMax: crossMax,
                fillMain: fillMain, fillCross: fillCross, fractions: fractions)
        }

        let totalGap = flow.count > 1 ? gap * CGFloat(flow.count - 1) : 0
        var mains = [CGFloat](repeating: 0, count: subviews.count)
        var crosses = [CGFloat](repeating: 0, count: subviews.count)
        var mainProposals = [CGFloat?](repeating: nil, count: subviews.count)
        var used: CGFloat = 0

        // Rows measure without a height: a stretched child takes the row's
        // height only when placed. Columns offer their width, to wrap in.
        let measureCross = row ? nil : crossMax
        func measure(_ i: Int, main proposedMain: CGFloat?) {
            let fixed = fractions(datas[i])
            let m = fixed.main ?? proposedMain
            let s = subviews[i].sizeThatFits(size(main: m, cross: fixed.cross ?? measureCross))
            mains[i] = fixed.main ?? main(s)
            crosses[i] = fixed.cross ?? cross(s)
            mainProposals[i] = m
            used += mains[i]
        }

        // In a column only what scrolls or clips shrinks below its content.
        func shrinks(_ d: FlexChildData) -> Bool { d.shrink > 0 && (row || d.clips) }
        let rigid = flow.filter { datas[$0].grow <= 0 && !shrinks(datas[$0]) }
        let shrinkable = flow.filter { datas[$0].grow <= 0 && shrinks(datas[$0]) }
        let growing = flow.filter { datas[$0].grow > 0 }

        // 1. Rigid children first, at their own size, so they're never crushed.
        for i in rigid { measure(i, main: row ? mainMax : nil) }

        // 2. Shrinkable ones in what's left, shrunk by their share when they overflow.
        if let mainMax {
            let avail = max(mainMax - used - totalGap, 0)
            if shrinkable.count == 1 {
                measure(shrinkable[0], main: avail)
            } else if shrinkable.count > 1 {
                let desired = shrinkable.map { i in
                    fractions(datas[i]).main ?? main(subviews[i].sizeThatFits(size(main: nil, cross: measureCross)))
                }
                let sum = desired.reduce(0, +)
                if sum <= avail {
                    for i in shrinkable { measure(i, main: avail) }
                } else {
                    let overflow = sum - avail
                    let weight = zip(shrinkable, desired).reduce(0) { $0 + datas[$1.0].shrink * $1.1 }
                    for (n, i) in shrinkable.enumerated() {
                        let cut =
                            weight > 0
                            ? overflow * datas[i].shrink * desired[n] / weight : overflow / CGFloat(shrinkable.count)
                        measure(i, main: max(desired[n] - cut, 0))
                    }
                }
            }
        } else {
            for i in shrinkable { measure(i, main: nil) }
        }

        // 3. Growing children split the rest by `grow`.
        if let mainMax {
            let free = max(mainMax - used - totalGap, 0)
            let total = growing.reduce(0) { $0 + datas[$1].grow }
            var given: CGFloat = 0
            for (n, i) in growing.enumerated() {
                let share = n == growing.count - 1 ? max(free - given, 0) : max(free * datas[i].grow / total, 0)
                given += share
                let s = subviews[i].sizeThatFits(size(main: share, cross: fractions(datas[i]).cross ?? measureCross))
                mains[i] = share
                crosses[i] = fractions(datas[i]).cross ?? cross(s)
                mainProposals[i] = share
                used += share
            }
        } else {
            for i in growing { measure(i, main: nil) }
        }

        let content = used + totalGap
        // As tall as the content (no more than offered), or all that's
        // offered when stretched.
        let containerMain = mainMax.map { fillMain ? $0 : min(content, $0) } ?? content
        let maxChildCross = flow.map { crosses[$0] }.max() ?? 0
        let containerCross = crossMax.map { fillCross ? $0 : min(maxChildCross, $0) } ?? maxChildCross

        // Baselines, for rows whose children align by them.
        var baselines = [CGFloat?](repeating: nil, count: subviews.count)
        var maxBaseline: CGFloat = 0
        if row {
            for i in flow where (datas[i].alignSelf ?? alignItems) == .baseline {
                let d = subviews[i].dimensions(in: size(main: mainProposals[i], cross: crossMax))
                let b = d[VerticalAlignment.firstTextBaseline]
                baselines[i] = b
                maxBaseline = max(maxBaseline, b)
            }
        }

        let extra = max(containerMain - content, 0)
        var pos: CGFloat =
            switch justify {
            case .start, .between: 0
            case .center: extra / 2
            case .end: extra
            case .around: flow.isEmpty ? 0 : extra / CGFloat(flow.count * 2)
            }
        let step: CGFloat =
            switch justify {
            case .between: flow.count > 1 ? extra / CGFloat(flow.count - 1) : 0
            case .around: flow.isEmpty ? 0 : extra / CGFloat(flow.count)
            default: 0
            }
        for i in flow {
            let align = datas[i].alignSelf ?? alignItems
            var c = crosses[i]
            // Placed at the size it measured, unless it's stretched across the line.
            var crossProposal = fractions(datas[i]).cross ?? c
            if align == .stretch && fractions(datas[i]).cross == nil {
                c = containerCross
                crossProposal = containerCross
            }
            let crossPos: CGFloat =
                switch align {
                case .start, .stretch: 0
                case .center: (containerCross - c) / 2
                case .end: containerCross - c
                case .baseline:
                    baselines[i].map { max(maxBaseline - $0, 0) } ?? (containerCross - c) / 2
                }
            let origin = row ? CGPoint(x: pos, y: crossPos) : CGPoint(x: crossPos, y: pos)
            let frameSize = row ? CGSize(width: mains[i], height: c) : CGSize(width: c, height: mains[i])
            let p = size(main: mainProposals[i] ?? mains[i], cross: crossProposal)
            items[i] = Item(frame: CGRect(origin: origin, size: frameSize), proposal: p)
            pos += mains[i] + gap + step
        }

        let box = row ? CGSize(width: containerMain, height: containerCross) : CGSize(width: containerCross, height: containerMain)
        placeAbsolute(datas: datas, subviews: subviews, box: box, items: &items)
        return Arranged(size: box, items: items)
    }

    /// Lines of children, each as long as fits.
    private func wrapped(
        flow: [Int], subviews: Subviews, datas: [FlexChildData], mainMax: CGFloat?, crossMax: CGFloat?,
        fillMain: Bool, fillCross: Bool, fractions: (FlexChildData) -> (main: CGFloat?, cross: CGFloat?)
    ) -> Arranged {
        var items = [Item?](repeating: nil, count: subviews.count)
        var sizes = [CGSize](repeating: .zero, count: subviews.count)
        for i in flow {
            let f = fractions(datas[i])
            let s = subviews[i].sizeThatFits(size(main: f.main ?? mainMax, cross: f.cross ?? nil))
            sizes[i] = row ? CGSize(width: f.main ?? s.width, height: f.cross ?? s.height)
                : CGSize(width: f.cross ?? s.width, height: f.main ?? s.height)
        }
        var lines: [[Int]] = []
        var line: [Int] = []
        var lineMain: CGFloat = 0
        for i in flow {
            let m = main(sizes[i])
            if let mainMax, !line.isEmpty, lineMain + gap + m > mainMax {
                lines.append(line)
                line = []
                lineMain = 0
            }
            lineMain += (line.isEmpty ? 0 : gap) + m
            line.append(i)
        }
        if !line.isEmpty { lines.append(line) }
        let widest = lines.map { l in l.reduce(0) { $0 + main(sizes[$1]) } + gap * CGFloat(max(l.count - 1, 0)) }.max() ?? 0
        let containerMain = fillMain ? (mainMax ?? widest) : widest
        var crossPos: CGFloat = 0
        for l in lines {
            let lineCross = l.map { cross(sizes[$0]) }.max() ?? 0
            let content = l.reduce(0) { $0 + main(sizes[$1]) } + gap * CGFloat(max(l.count - 1, 0))
            let extra = max(containerMain - content, 0)
            var pos: CGFloat =
                switch justify {
                case .center: extra / 2
                case .end: extra
                default: 0
                }
            let step: CGFloat =
                switch justify {
                case .between where l.count > 1: extra / CGFloat(l.count - 1)
                case .around: extra / CGFloat(l.count)
                default: 0
                }
            if justify == .around { pos = step / 2 }
            for i in l {
                let c = cross(sizes[i])
                let offset: CGFloat =
                    switch datas[i].alignSelf ?? alignItems {
                    case .center: (lineCross - c) / 2
                    case .end: lineCross - c
                    default: 0
                    }
                let origin = row ? CGPoint(x: pos, y: crossPos + offset) : CGPoint(x: crossPos + offset, y: pos)
                items[i] = Item(frame: CGRect(origin: origin, size: sizes[i]), proposal: ProposedViewSize(sizes[i]))
                pos += main(sizes[i]) + gap + step
            }
            crossPos += lineCross + gap
        }
        let totalCross = max(crossPos - (lines.isEmpty ? 0 : gap), 0)
        let containerCross = fillCross ? (crossMax ?? totalCross) : totalCross
        let box = row ? CGSize(width: containerMain, height: containerCross) : CGSize(width: containerCross, height: containerMain)
        placeAbsolute(datas: datas, subviews: subviews, box: box, items: &items)
        return Arranged(size: box, items: items)
    }

    /// Absolute children over the box, by their insets; stretched between
    /// two opposite ones.
    private func placeAbsolute(datas: [FlexChildData], subviews: Subviews, box: CGSize, items: inout [Item?]) {
        for (i, data) in datas.enumerated() {
            guard let ins = data.absolute else { continue }
            let w: CGFloat? = (ins.left != nil && ins.right != nil) ? max(box.width - ins.left! - ins.right!, 0) : nil
            let h: CGFloat? = (ins.top != nil && ins.bottom != nil) ? max(box.height - ins.top! - ins.bottom!, 0) : nil
            let p = ProposedViewSize(width: w ?? box.width, height: h ?? box.height)
            let s = subviews[i].sizeThatFits(p)
            let size = CGSize(width: w ?? s.width, height: h ?? s.height)
            let x = ins.left ?? ins.right.map { box.width - $0 - size.width } ?? 0
            let y = ins.top ?? ins.bottom.map { box.height - $0 - size.height } ?? 0
            items[i] = Item(frame: CGRect(origin: CGPoint(x: x, y: y), size: size), proposal: ProposedViewSize(size))
        }
    }
}
