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

/// Shared header for code blocks and diagram loading cards: language/label on
/// the left and a 44 pt Copy button on the right.
struct CodeCardHeader: View {
    let label: String
    let code: String
    var error = false
    @State private var copied = false

    var body: some View {
        HStack {
            Text(label)
                .font(.caption)
                .foregroundStyle(error ? HalColors.danger : HalColors.textMuted)
                .lineLimit(1)
            Spacer(minLength: 8)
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
                .foregroundStyle(copied ? HalColors.success : HalColors.textMuted)
                .padding(.horizontal, 10)
                .frame(minWidth: 44, minHeight: 44)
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
        .padding(.trailing, 4)
        .frame(minHeight: 44)
    }
}

/// A diff's text, colored once per change of `code` rather than on every
/// redraw of its block (a streaming reply redraws on each delta).
private struct DiffText: View, Equatable {
    let code: String

    var body: some View {
        Text(DiffLine.text(code))
    }
}

/// How a line of a diff is drawn (Android's `diffLine`).
enum DiffLine: Equatable {
    case added, removed, other

    /// A `+` line is added and a `-` line removed; the `+++ ` and
    /// `--- ` file headers are neither, as on the Mac.
    init(_ line: Substring) {
        if line.hasPrefix("+++ ") || line.hasPrefix("--- ") {
            self = .other
        } else if line.hasPrefix("+") {
            self = .added
        } else if line.hasPrefix("-") {
            self = .removed
        } else {
            self = .other
        }
    }

    /// A diff's text with its added lines green and its removed lines red.
    static func text(_ code: String) -> AttributedString {
        var text = AttributedString()
        for (i, line) in code.split(separator: "\n", omittingEmptySubsequences: false).enumerated() {
            if i > 0 { text.append(AttributedString("\n")) }
            var run = AttributedString(line)
            switch DiffLine(line) {
            case .added: run.foregroundColor = HalColors.diffAddText
            case .removed: run.foregroundColor = HalColors.diffDelText
            case .other: break
            }
            text.append(run)
        }
        return text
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

    var body: some View {
        let border = error ? HalColors.danger.opacity(0.35) : HalColors.border
        let header = label.flatMap { $0.isBlank ? nil : $0 } ?? Strings.codePlain
        let diff = !error && label?.caseInsensitiveCompare("diff") == .orderedSame
        VStack(alignment: .leading, spacing: 0) {
            CodeCardHeader(label: header, code: code, error: error)
            HalDivider(color: border)
            let text = Group {
                if diff { DiffText(code: code).equatable() } else { Text(code) }
            }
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
                HalDivider(color: border)
                Text(footnote)
                    .font(.caption2)
                    .foregroundStyle(HalColors.textMuted)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
            }
        }
        .background(HalColors.codeBg, in: RoundedRectangle(cornerRadius: HalRadii.card))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.card).stroke(border))
        .accessibilityIdentifier("codeBlock")
    }
}
