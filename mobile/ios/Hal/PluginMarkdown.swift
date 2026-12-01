import SwiftUI

/// Markdown in a plugin view (`UiKind.Markdown`): paragraphs, headings,
/// lists, quotes, code, tables and folds, with links that open web pages or
/// fire the plugin's action. Kept small: once the conversation's markdown
/// view (stage 3, T-1fxf) lands, plugin views draw through it instead.
struct PluginMarkdown: View {
    let blocks: [MdBlock]
    let onAction: (String) -> Void
    /// A web page: its Mac plugin's panel, else the browser.
    let onLink: (URL) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { _, block in
                MdBlockView(block: block)
            }
        }
        .environment(
            \.openURL,
            OpenURLAction { url in
                if url.scheme == actionScheme, let action = url.absoluteString.dropFirst(actionScheme.count + 1)
                    .removingPercentEncoding
                {
                    onAction(action)
                    return .handled
                }
                if ["http", "https"].contains(url.scheme?.lowercased()) {
                    onLink(url)
                    return .handled
                }
                // Nothing else a plugin writes leaves the app.
                return .discarded
            })
    }
}

private let actionScheme = "hal-plugin-action"

private struct MdBlockView: View {
    let block: MdBlock

    var body: some View {
        switch block {
        case .paragraph(let spans):
            Text(attributed(spans)).font(.subheadline).foregroundStyle(HalColors.text)
        case .heading(let level, let spans):
            Text(attributed(spans))
                .font(level <= 1 ? .title3.bold() : level == 2 ? .headline : .subheadline.bold())
                .foregroundStyle(HalColors.text)
        case .code(let language, let code, _):
            VStack(alignment: .leading, spacing: 0) {
                if let language, !language.isEmpty {
                    Text(language).font(.caption2).foregroundStyle(HalColors.textFaint).padding([.horizontal, .top], 10)
                }
                ScrollView(.horizontal, showsIndicators: false) {
                    Text(code).font(.system(size: 13, design: .monospaced)).foregroundStyle(HalColors.text)
                        .textSelection(.enabled).padding(10)
                }
            }
            .background(HalColors.codeBg, in: RoundedRectangle(cornerRadius: HalRadii.card))
            .overlay(RoundedRectangle(cornerRadius: HalRadii.card).strokeBorder(HalColors.border))
        case .quote(let blocks):
            HStack(spacing: 10) {
                Rectangle().fill(HalColors.borderStrong).frame(width: 3)
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(Array(blocks.enumerated()), id: \.offset) { MdBlockView(block: $0.element) }
                }
            }
        case .itemList(let ordered, let start, let items):
            VStack(alignment: .leading, spacing: 4) {
                ForEach(Array(items.enumerated()), id: \.offset) { i, item in
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text(item.checked.map { $0 ? "☑" : "☐" } ?? (ordered ? "\(Int(start) + i)." : "•"))
                            .font(.subheadline).foregroundStyle(HalColors.textMuted)
                        VStack(alignment: .leading, spacing: 4) {
                            ForEach(Array(item.blocks.enumerated()), id: \.offset) { MdBlockView(block: $0.element) }
                        }
                    }
                }
            }
        case .table(_, let header, let rows):
            ScrollView(.horizontal, showsIndicators: false) {
                Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 6) {
                    GridRow {
                        ForEach(Array(header.enumerated()), id: \.offset) {
                            Text(attributed($0.element.spans)).font(.subheadline.bold())
                        }
                    }
                    ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                        GridRow {
                            ForEach(Array(row.cells.enumerated()), id: \.offset) {
                                Text(attributed($0.element.spans)).font(.subheadline)
                            }
                        }
                    }
                }
                .foregroundStyle(HalColors.text)
                .padding(10)
            }
            .overlay(RoundedRectangle(cornerRadius: HalRadii.card).strokeBorder(HalColors.border))
        case .rule:
            Divider().overlay(HalColors.border)
        case .details(let summary, let blocks, let open):
            MdDetails(summary: summary, blocks: blocks, open: open)
        }
    }
}

/// `<details>`: folded unless `open`, a tap on its summary folds it.
private struct MdDetails: View {
    let summary: [MdSpan]
    let blocks: [MdBlock]
    @State private var expanded: Bool

    init(summary: [MdSpan], blocks: [MdBlock], open: Bool) {
        self.summary = summary
        self.blocks = blocks
        _expanded = State(initialValue: open)
    }

    var body: some View {
        DisclosureGroup(isExpanded: $expanded) {
            VStack(alignment: .leading, spacing: 6) {
                ForEach(Array(blocks.enumerated()), id: \.offset) { MdBlockView(block: $0.element) }
            }
        } label: {
            Text(attributed(summary)).font(.subheadline).foregroundStyle(HalColors.text)
        }
        .tint(HalColors.textMuted)
    }
}

/// Spans as one styled run of text; links open web pages or fire the
/// plugin's action.
private func attributed(_ spans: [MdSpan]) -> AttributedString {
    var out = AttributedString()
    for span in spans {
        var run = AttributedString(span.text)
        var intent: InlinePresentationIntent = []
        if span.bold { intent.insert(.stronglyEmphasized) }
        if span.italic { intent.insert(.emphasized) }
        if span.code { intent.insert(.code) }
        if span.strike { intent.insert(.strikethrough) }
        run.inlinePresentationIntent = intent
        if span.code { run.font = .system(.subheadline, design: .monospaced) }
        if let action = span.action,
            let encoded = action.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed),
            let url = URL(string: "\(actionScheme):\(encoded)")
        {
            run.link = url
            run.foregroundColor = HalColors.accent
        } else if let link = span.link, let url = URL(string: link) {
            run.link = url
            run.foregroundColor = HalColors.accent
        }
        out += run
    }
    return out
}
