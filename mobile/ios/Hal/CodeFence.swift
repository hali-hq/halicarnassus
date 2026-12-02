import SwiftUI

extension EnvironmentValues {
    /// The open thread's code-block views (`FenceCard.swift`); nil outside a
    /// conversation, and inside a plugin's own markdown (no views in views).
    @Entry var fenceHost: FenceHost?
}

/// A fenced code block in markdown. Every one goes through here: one a Mac
/// plugin claims (`fence`: a `mermaid` or `vega-lite` block, say) draws as
/// that plugin's view (`FenceBlock`, T-f3mp) in a conversation; any other,
/// or one still streaming (the core sets `fence` once it's closed), as code.
struct CodeFence: View {
    let language: String?
    let code: String
    /// The plugin view the Mac draws this block with, if one claims it.
    let fence: FenceMount?

    @Environment(\.fenceHost) private var host

    var body: some View {
        if let fence, let host {
            FenceBlock(language: language, code: code, fence: fence, host: host)
        } else {
            CodeBlock(code: code, label: language)
        }
    }
}

/// Code and tool output: monospaced, bordered, with its language (or
/// label) and Copy. Lines scroll sideways, or with `wrap` wrap and stop at
/// `maxLines` (Copy still takes it all).
struct CodeBlock: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    let code: String
    var label: String?
    var error = false
    var wrap = false
    var maxLines: Int?
    /// A line under the code (why a plugin view isn't drawing it).
    var footnote: String?

    @State private var copied = false

    var body: some View {
        let border = error ? HalColors.danger.opacity(0.35) : HalColors.border
        let header = label.flatMap { $0.isBlank ? nil : $0 } ?? Strings.codePlain
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(header)
                    .font(.caption)
                    .foregroundStyle(error ? HalColors.danger : HalColors.textFaint)
                Spacer()
                Button {
                    Haptics.confirm()
                    UIPasteboard.general.string = code
                    copied = true
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: copied ? "checkmark" : "doc.on.doc")
                            .font(.system(size: 12))
                        Text(copied ? Strings.copied : Strings.copy).font(.caption)
                    }
                    .foregroundStyle(copied ? HalColors.success : HalColors.textFaint)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .task(id: copied) {
                    guard copied else { return }
                    try? await Task.sleep(for: .milliseconds(1500))
                    copied = false
                }
            }
            .padding(.leading, 12)
            .padding(.trailing, 6)
            .padding(.vertical, 4)
            Rectangle().fill(border).frame(height: 1)
            let text = Text(code)
                .font(.code(13, typeSize))
                .lineSpacing(4)
                .foregroundStyle(error ? HalColors.danger : HalColors.text)
                .textSelection(.enabled)
            Group {
                if wrap {
                    text.lineLimit(maxLines)
                        .frame(maxWidth: .infinity, alignment: .leading)
                } else {
                    ScrollView(.horizontal, showsIndicators: false) {
                        text.fixedSize(horizontal: true, vertical: false)
                            .padding(.trailing, 12)
                    }
                }
            }
            .padding(.leading, 12)
            .padding(.trailing, wrap ? 12 : 0)
            .padding(.vertical, 10)
            if let footnote {
                Rectangle().fill(border).frame(height: 1)
                Text(footnote)
                    .font(.caption2)
                    .foregroundStyle(HalColors.textFaint)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
            }
        }
        .background(HalColors.codeBg, in: RoundedRectangle(cornerRadius: HalRadii.card))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.card).stroke(border))
        .accessibilityIdentifier("codeBlock")
    }
}
