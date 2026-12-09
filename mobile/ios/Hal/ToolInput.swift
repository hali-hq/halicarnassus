import SwiftUI

/// Lines or to-dos a row's box shows before "… N more", as the Mac's row does.
private let rowLines = 40

/// A tool's input read as the Mac's row reads it (`InputView`): a command,
/// a diff, a file's text, a checklist, a plan. Copy copies its `source`.
/// `footnote`: why it ends early.
struct ReadableBox: View {
    let view: InputView
    let label: String
    let source: String
    var footnote: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            CodeCardHeader(label: label, code: source)
            HalDivider(color: HalColors.border).padding(.bottom, 6)
            switch view {
            case .lines(_, let preview):
                ForEach(Array(preview.enumerated()), id: \.offset) { _, line in
                    InputLineText(line: line)
                }
            case .todos(let items):
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(items.prefix(rowLines).enumerated()), id: \.offset) { _, todo in
                        TodoRow(todo: todo)
                    }
                }
                .padding(.horizontal, 12)
                MoreLines(total: items.count)
            case .plan(let blocks):
                MarkdownView(blocks: blocks).padding(.horizontal, 12)
            }
            if let footnote {
                Text(footnote)
                    .font(.footnote)
                    .foregroundStyle(HalColors.textMuted)
                    .padding(.horizontal, 12)
                    .padding(.top, 6)
            }
        }
        .padding(.bottom, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(HalColors.codeBg, in: RoundedRectangle(cornerRadius: HalRadii.card))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.card).stroke(HalColors.border))
        .clipShape(RoundedRectangle(cornerRadius: HalRadii.card))
    }
}

private struct MoreLines: View {
    let total: Int

    var body: some View {
        if total > rowLines {
            Text(Strings.toolMoreLines(total - rowLines))
                .font(.footnote)
                .foregroundStyle(HalColors.textFaint)
                .padding(.horizontal, 12)
                .padding(.vertical, 2)
        }
    }
}

/// One line of a command, diff or file, coloured by its kind.
private struct InputLineText: View {
    let line: InputLine
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        if line.kind == .gap {
            Spacer().frame(height: 8)
        } else if line.kind == .more {
            Text(Strings.toolMoreLines(Int(line.text) ?? 0))
                .font(.footnote)
                .foregroundStyle(HalColors.textFaint)
                .padding(.horizontal, 12)
                .padding(.vertical, 2)
        } else {
            let (fg, bg): (Color, Color) =
                switch line.kind {
                case .added: (HalColors.success, HalColors.diffAddBg)
                case .removed: (HalColors.danger, HalColors.diffDelBg)
                case .header: (HalColors.textFaint, .clear)
                case .command: (HalColors.text, .clear)
                default: (HalColors.textMuted, .clear)
                }
            Text(verbatim: line.text)
                .font(.code(13, typeSize))
                .foregroundStyle(fg)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 12)
                .background(bg)
        }
    }
}

private struct TodoRow: View {
    let todo: TodoView

    var body: some View {
        let (mark, color, status): (String, Color, String) =
            switch todo.status {
            case .done: ("☑", HalColors.textFaint, Strings.todoDone)
            case .inProgress: ("◐", HalColors.accent, Strings.todoInProgress)
            case .pending: ("☐", HalColors.textMuted, Strings.todoPending)
            }
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(mark).frame(width: 20, alignment: .center).accessibilityHidden(true)
            Text(todo.text)
        }
        .font(.subheadline)
        .foregroundStyle(color)
        .accessibilityElement(children: .combine)
        .accessibilityValue(status)
    }
}

/// `view` in the full-screen viewer, lazily for a long one, under `note`
/// (why it ends early) if any.
struct ReadableViewer: View {
    let view: InputView
    let note: String?

    var body: some View {
        VStack(spacing: 0) {
            if let note {
                Text(note)
                    .font(.footnote)
                    .foregroundStyle(HalColors.textMuted)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 16)
                    .padding(.vertical, 10)
                    .background(HalColors.warningSoft)
            }
            ScrollView {
                switch view {
                case .lines(let lines, _):
                    LazyVStack(alignment: .leading, spacing: 0) {
                        ForEach(lines.indices, id: \.self) { InputLineText(line: lines[$0]) }
                    }
                    .padding(.vertical, 10)
                case .todos(let items):
                    LazyVStack(alignment: .leading, spacing: 6) {
                        ForEach(items.indices, id: \.self) { TodoRow(todo: items[$0]) }
                    }
                    .padding(16)
                case .plan(let blocks):
                    MarkdownView(blocks: blocks).padding(16)
                }
            }
            .textSelection(.enabled)
            .background(view.isLines ? HalColors.codeBg : HalColors.appBg)
            .accessibilityIdentifier("fullOutput.readable")
        }
    }
}

/// "7 steps · Read src/main.rs" under an Agent's row, from the item's meta.
struct StepsLine: View {
    let steps: UInt32
    let last: String?

    var body: some View {
        let count = Strings.toolSteps(Int(steps))
        Text(last.map { $0.isBlank ? count : "\(count) · \($0)" } ?? count)
            .font(.footnote)
            .foregroundStyle(HalColors.textFaint)
            .lineLimit(1)
            .accessibilityIdentifier("transcript.steps")
    }
}

/// A subagent's steps, fetched when its row opens and let go when it closes.
/// While it runs, each new step outdates them and they load again; the list
/// already shown stays until the new one is in.
struct SubSteps: View {
    let item: Int64
    let transcript: TranscriptState
    /// The steps read from the last text that loaded (nil: it didn't parse),
    /// and that text.
    @State private var shown: (steps: [SubStepView]?, text: String)?

    var body: some View {
        let state = transcript.details[DetailKey(item: item, part: .subSteps)]?.state
        VStack(alignment: .leading, spacing: 6) {
            if case .failed(let reason) = state {
                HStack {
                    Text(Strings.toolStepsFailed(reason))
                        .font(.footnote)
                        .foregroundStyle(HalColors.textMuted)
                    Spacer()
                    Button(Strings.retry) { load() }
                        .frame(minWidth: 44, minHeight: 44)
                        .contentShape(Rectangle())
                }
            } else if let shown {
                if let steps = shown.steps {
                    ForEach(Array(steps.enumerated()), id: \.offset) { _, step in StepRow(step: step) }
                } else {
                    CodeBlock(code: shown.text, label: Strings.toolStepsHeading, footnote: Strings.fullOutputRest)
                }
            } else {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text(Strings.toolStepsLoading).font(.footnote).foregroundStyle(HalColors.textMuted)
                }
            }
        }
        .padding(.leading, 12)
        .overlay(alignment: .leading) { Rectangle().fill(HalColors.borderStrong).frame(width: 1) }
        .accessibilityIdentifier("transcript.subSteps")
        .onAppear { load() }
        .onDisappear { transcript.releaseDetail(item: item, part: .subSteps) }
        .task(id: state) {
            switch state {
            case .outdated: load()
            case .ready(let text, _):
                let steps = await Task.detached { readSubSteps(json: text) }.value
                shown = (steps, text)
            default: break
            }
        }
    }

    private func load() { transcript.requestDetail(item: item, part: .subSteps) }
}

private struct StepRow: View {
    let step: SubStepView

    var body: some View {
        switch step {
        case .text(let blocks):
            MarkdownView(blocks: blocks, spacing: 6)
        case .tool(let title, let detail, let status):
            HStack(spacing: 8) {
                Text(title).font(.caption.weight(.medium)).foregroundStyle(HalColors.textMuted).lineLimit(1)
                Text(detail)
                    .font(.system(.caption, design: .monospaced))
                    .foregroundStyle(HalColors.textFaint)
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                switch status {
                case .running:
                    PulsingDot(size: 8, color: HalColors.accent, label: Strings.threadRunning).frame(width: 8, height: 8)
                case .done:
                    Image(systemName: "checkmark").font(.caption2).foregroundStyle(HalColors.success)
                        .accessibilityLabel(Strings.toolSucceeded)
                case .failed:
                    Image(systemName: "xmark").font(.caption2).foregroundStyle(HalColors.danger)
                        .accessibilityLabel(Strings.toolFailed)
                }
            }
        }
    }
}

extension InputView {
    /// Lines in a code font (drawn on the code background), not prose.
    var isLines: Bool {
        if case .lines = self { true } else { false }
    }
}

/// An Agent's report in a card, as the Mac's row draws it.
struct AgentReport: View {
    let blocks: [MdBlock]

    var body: some View {
        MarkdownView(blocks: blocks)
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(HalColors.surface, in: RoundedRectangle(cornerRadius: HalRadii.card))
            .overlay(RoundedRectangle(cornerRadius: HalRadii.card).stroke(HalColors.border))
    }
}
