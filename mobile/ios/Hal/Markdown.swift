import SwiftUI

/// Markdown the core parsed (`MdBlock`), drawn with SwiftUI's own text
/// (Android's `Markdown.kt`). Each block redraws only when it changed, so a
/// streaming reply redraws its last block.
struct MarkdownView: View {
    let blocks: [MdBlock]
    var spacing: CGFloat = 10

    var body: some View {
        VStack(alignment: .leading, spacing: spacing) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { _, block in
                MarkdownBlockView(block: block).equatable()
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Where tapped links in markdown go: web links open in the browser, links
/// to a picture on the Mac open the thread's viewer.
enum MarkdownLink {
    static let imageScheme = "hal-image"

    static func image(_ ref: String) -> URL? {
        var parts = URLComponents()
        parts.scheme = imageScheme
        parts.host = "open"
        parts.queryItems = [URLQueryItem(name: "ref", value: ref)]
        return parts.url
    }

    /// The picture a `image(_:)` link opens.
    static func imageRef(_ url: URL) -> String? {
        guard url.scheme == imageScheme else { return nil }
        return URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "ref" }?.value
    }

    static let actionScheme = "hal-plugin-action"

    /// A link that fires a plugin view's action (`MdSpan.action`).
    static func action(_ action: String) -> URL? {
        var parts = URLComponents()
        parts.scheme = actionScheme
        parts.host = "run"
        parts.queryItems = [URLQueryItem(name: "action", value: action)]
        return parts.url
    }

    /// The action an `action(_:)` link fires.
    static func action(_ url: URL) -> String? {
        guard url.scheme == actionScheme else { return nil }
        return URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "action" }?
            .value
    }

    /// `link` if it's a web link: the core only passes those; check again
    /// before making one tappable.
    static func web(_ link: String?) -> URL? {
        guard let link, let url = URL(string: link), let scheme = url.scheme?.lowercased(),
            scheme == "https" || scheme == "http"
        else { return nil }
        return url
    }
}

private struct MarkdownBlockView: View, Equatable {
    let block: MdBlock

    var body: some View {
        switch block {
        case .paragraph(let spans):
            RichText(spans: spans, font: .body)
        case .heading(let level, let spans):
            RichText(spans: spans, font: headingFont(level))
        case .code(let language, let code, let fence):
            CodeFence(language: language, code: code, fence: fence)
        case .quote(let blocks):
            HStack(alignment: .top, spacing: 12) {
                Rectangle().fill(HalColors.borderStrong).frame(width: 2)
                AnyView(MarkdownView(blocks: blocks))
                    .environment(\.markdownColor, HalColors.textMuted)
            }
            .fixedSize(horizontal: false, vertical: true)
        case .itemList(let ordered, let start, let items):
            VStack(alignment: .leading, spacing: 4) {
                ForEach(Array(items.enumerated()), id: \.offset) { i, item in
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Text(marker(item.checked, ordered: ordered, number: start + UInt64(i)))
                            .foregroundStyle(HalColors.textFaint)
                            .frame(minWidth: 20, alignment: .trailing)
                        AnyView(MarkdownView(blocks: item.blocks, spacing: 6))
                    }
                }
            }
        case .table(let alignments, let header, let rows):
            MarkdownTable(alignments: alignments, header: header, rows: rows)
        case .rule:
            Rectangle().fill(HalColors.border).frame(height: 1)
        case .details(let summary, let blocks, let open):
            DetailsBlock(summary: summary, blocks: blocks, startsOpen: open)
        }
    }

    private func headingFont(_ level: UInt8) -> Font {
        switch level {
        case 1: .title2.weight(.semibold)
        case 2: .title3.weight(.semibold)
        case 3: .headline
        default: .subheadline.weight(.semibold)
        }
    }

    private func marker(_ checked: Bool?, ordered: Bool, number: UInt64) -> String {
        switch checked {
        case true?: "☑"
        case false?: "☐"
        case nil: ordered ? "\(number)." : "•"
        }
    }
}

/// An HTML `<details>`: its summary on a row that folds the rest away,
/// folded unless it said `open`.
private struct DetailsBlock: View {
    let summary: [MdSpan]
    let blocks: [MdBlock]
    let startsOpen: Bool
    @State private var open: Bool?

    var body: some View {
        let isOpen = open ?? startsOpen
        VStack(alignment: .leading, spacing: 6) {
            Button {
                open = !isOpen
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: isOpen ? "chevron.down" : "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(HalColors.textFaint)
                        .frame(width: 18)
                    if summary.isEmpty {
                        Text(Strings.mdDetails)
                    } else {
                        RichText(spans: summary, font: .body)
                    }
                    Spacer(minLength: 0)
                }
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if isOpen {
                AnyView(MarkdownView(blocks: blocks)).padding(.leading, 24)
            }
        }
    }
}

extension EnvironmentValues {
    /// The color markdown text takes (a quote's is muted).
    @Entry var markdownColor: Color = HalColors.text
}

/// A run of styled text. Pictures on a line of their own show as pictures
/// (`PictureRow`); among text, as tall as the text (or as the HTML says),
/// their alt text until they've loaded.
struct RichText: View {
    let spans: [MdSpan]
    let font: Font
    var alignment: TextAlignment = .leading

    @Environment(\.markdownColor) private var color

    var body: some View {
        let pictures = spans.contains { $0.picture?.image != nil }
        Group {
            if pictures && spans.allSatisfy({ $0.picture != nil || $0.text.isBlank }) {
                PictureRow(spans: spans)
            } else if pictures {
                InlinePictureText(spans: spans)
            } else {
                Text(attributedText(spans))
            }
        }
        .font(font)
        .foregroundStyle(color)
        .tint(HalColors.info)
        .multilineTextAlignment(alignment)
        .textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
    }
}

/// `spans` as one attributed string: bold, italic, struck, code and small
/// runs, and web and picture links. Sizes come from the text's font (bold
/// in a heading is heading-sized): only `small` sets one.
func attributedText(_ spans: [MdSpan]) -> AttributedString {
    var out = AttributedString()
    for span in spans { out.append(attributedRun(span)) }
    return out
}

private func attributedRun(_ span: MdSpan) -> AttributedString {
    var run = AttributedString(span.text)
    var intent: InlinePresentationIntent = []
    if span.bold { intent.insert(.stronglyEmphasized) }
    if span.italic { intent.insert(.emphasized) }
    if span.code {
        intent.insert(.code)
        run.foregroundColor = HalColors.accentHover
        run.backgroundColor = HalColors.surfaceRaised
    }
    if !intent.isEmpty { run.inlinePresentationIntent = intent }
    if span.small { run.font = span.bold ? .footnote.weight(.semibold) : .footnote }
    if span.strike { run.strikethroughStyle = .single }
    // A picture on the Mac opens in the thread's viewer; a web link in the browser.
    if let url = span.action.flatMap(MarkdownLink.action) ?? span.image.flatMap(MarkdownLink.image)
        ?? MarkdownLink.web(span.link)
        ?? span.picture?.image.flatMap(MarkdownLink.image)
    {
        run.link = url
        run.foregroundColor = HalColors.info
        run.underlineStyle = .single
    }
    return run
}

/// Text with pictures in it (badges, icons): each drawn as tall as the line
/// (or at the size the HTML gives), its alt text until it has loaded.
private struct InlinePictureText: View {
    let spans: [MdSpan]
    @Environment(\.halMachine) private var machine
    @State private var images: [String: UIImage] = [:]

    var body: some View {
        var text = Text("")
        for span in spans {
            if let ref = span.picture?.image, let image = images[ref] {
                text = Text("\(text)\(Text(Image(uiImage: image)).baselineOffset(-3))")
            } else {
                text = Text("\(text)\(Text(attributedRun(span)))")
            }
        }
        return text.task(id: spans.compactMap { $0.picture?.image }) {
            guard let machine else { return }
            for span in spans {
                guard let picture = span.picture, let ref = picture.image, images[ref] == nil else { continue }
                let box = inlineBox(picture)
                guard
                    let loaded = await HalImages.shared.load(
                        ref, from: machine, maxPixels: pixels(forPoints: max(box.width, box.height) * 2))
                else { continue }
                images[ref] = fitted(loaded, picture: picture, box: box)
            }
        }
    }

    /// Where a picture among text goes: the HTML's size, else a line's height.
    private func inlineBox(_ picture: MdPicture) -> CGSize {
        let line: CGFloat = 20
        switch (picture.width, picture.height) {
        case let (w?, h?): return CGSize(width: CGFloat(w), height: CGFloat(h))
        case let (w?, nil): return CGSize(width: CGFloat(w), height: line)
        case let (nil, h?): return CGSize(width: CGFloat(h) * 12, height: CGFloat(h))
        default: return CGSize(width: line * 12, height: line)
        }
    }

    /// `image` drawn into its box (its own aspect ratio, as tall as fits),
    /// since a picture in text is drawn at its own size.
    private func fitted(_ image: UIImage, picture: MdPicture, box: CGSize) -> UIImage {
        let ratio = image.size.width / max(image.size.height, 1)
        var height = picture.height.map { CGFloat($0) } ?? box.height
        if let w = picture.width, picture.height == nil { height = CGFloat(w) / max(ratio, 0.01) }
        let size = CGSize(width: min(height * ratio, 320), height: min(height, 320 / max(ratio, 0.01)))
        return UIGraphicsImageRenderer(size: size).image { _ in image.draw(in: CGRect(origin: .zero, size: size)) }
    }
}

/// Web pictures on a line of their own (a screenshot, a row of badges): at
/// their size (or the one the HTML gave), no wider than the line. Until one
/// has loaded, or if it can't (or has no picture to load), its alt text shows.
private struct PictureRow: View {
    let spans: [MdSpan]
    @Environment(GalleryState.self) private var gallery: GalleryState?
    @Environment(\.openURL) private var openURL

    var body: some View {
        FlowLayout(spacing: 4) {
            ForEach(Array(spans.enumerated()), id: \.offset) { _, span in
                if let picture = span.picture {
                    if let ref = picture.image {
                        HalImage(ref: ref, maxPixels: pixels(forPoints: 400)) { image in
                            let ratio = picture.width.flatMap { w in picture.height.map { CGFloat(w / $0) } }
                                ?? image.size.width / max(image.size.height, 1)
                            let width = picture.width.map { CGFloat($0) }
                                ?? picture.height.map { CGFloat($0) * ratio } ?? image.size.width
                            Image(uiImage: image)
                                .resizable()
                                .aspectRatio(ratio, contentMode: .fit)
                                .frame(maxWidth: width)
                        } placeholder: { _ in
                            altText(span)
                        }
                        .onTapGesture {
                            if let url = MarkdownLink.web(span.link) { openURL(url) } else { gallery?.open(ref) }
                        }
                        .accessibilityLabel(span.text.isEmpty ? Strings.image : span.text)
                    } else {
                        altText(span)
                    }
                }
            }
        }
    }

    @ViewBuilder private func altText(_ span: MdSpan) -> some View {
        if !span.text.isEmpty {
            Text(attributedRun(span)).foregroundStyle(HalColors.textFaint)
        }
    }
}

/// Lays its children out in rows, wrapping when a row is full.
struct FlowLayout: Layout {
    var spacing: CGFloat = 8

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? .infinity
        var x: CGFloat = 0
        var y: CGFloat = 0
        var row: CGFloat = 0
        var widest: CGFloat = 0
        for subview in subviews {
            let size = subview.sizeThatFits(ProposedViewSize(width: width, height: nil))
            if x > 0 && x + size.width > width {
                y += row + spacing
                x = 0
                row = 0
            }
            x += size.width + spacing
            widest = max(widest, x - spacing)
            row = max(row, size.height)
        }
        return CGSize(width: min(widest, width), height: y + row)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var x = bounds.minX
        var y = bounds.minY
        var row: CGFloat = 0
        for subview in subviews {
            let size = subview.sizeThatFits(ProposedViewSize(width: bounds.width, height: nil))
            if x > bounds.minX && x + size.width > bounds.maxX {
                y += row + spacing
                x = bounds.minX
                row = 0
            }
            subview.place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(size))
            x += size.width + spacing
            row = max(row, size.height)
        }
    }
}

/// A table whose columns are as wide as their widest cell (72 to 240
/// points), scrolling sideways when it's wider than the screen.
private struct MarkdownTable: View {
    let alignments: [MdAlign]
    let header: [MdCell]
    let rows: [MdRow]

    var body: some View {
        let all = [header] + rows.map(\.cells)
        let columns = all.map(\.count).max() ?? 0
        if columns > 0 {
            ScrollView(.horizontal, showsIndicators: false) {
                Grid(horizontalSpacing: 0, verticalSpacing: 0) {
                    ForEach(Array(all.enumerated()), id: \.offset) { r, cells in
                        GridRow {
                            ForEach(0..<columns, id: \.self) { c in
                                cell(c < cells.count ? cells[c] : nil, row: r, column: c)
                            }
                        }
                        if r < all.count - 1 {
                            Rectangle().fill(HalColors.border).frame(height: 1).gridCellUnsizedAxes(.horizontal)
                        }
                    }
                }
                .clipShape(RoundedRectangle(cornerRadius: HalRadius.card))
                .overlay(RoundedRectangle(cornerRadius: HalRadius.card).stroke(HalColors.border))
                .padding(1)
            }
        }
    }

    private func cell(_ cell: MdCell?, row: Int, column: Int) -> some View {
        TableCell(
            spans: cell?.spans ?? [], header: row == 0, striped: row > 0 && row % 2 == 0,
            align: column < alignments.count ? alignments[column] : .none
        )
        .equatable()
    }
}

/// One cell; redrawn only when it changed (a table streaming in redraws its
/// last cells, not every one).
private struct TableCell: View, Equatable {
    let spans: [MdSpan]
    let header: Bool
    let striped: Bool
    let align: MdAlign

    var body: some View {
        let alignment: (TextAlignment, Alignment) =
            switch align {
            case .center: (.center, .center)
            case .right: (.trailing, .trailing)
            default: (.leading, .leading)
            }
        let background: Color = header ? HalColors.surfaceRaised : striped ? HalColors.text.opacity(0.035) : .clear
        return RichText(spans: spans, font: header ? .subheadline.weight(.semibold) : .subheadline, alignment: alignment.0)
            .frame(minWidth: 72, maxWidth: 240, maxHeight: .infinity, alignment: alignment.1)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: alignment.1)
            .background(background)
    }
}
