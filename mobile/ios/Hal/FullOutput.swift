import SwiftUI

/// The live thread's transcript a row of `actions` belongs to, or nil (an
/// archived thread).
@MainActor
func liveTranscript(_ actions: TranscriptActions) -> TranscriptState? {
    (actions as? TranscriptSource)?.transcript
}

/// A tool's Input or Output box. A tap anywhere on it (Copy aside) opens all
/// of it in the thread screen's sheet (`fullOutputSheet`); when it came cut
/// short, a line at its foot says so, and the sheet fetches the rest.
/// Nothing loads before the tap. In an archived thread (`transcript` nil)
/// it's a plain box.
struct ToolBox: View {
    let text: String
    let label: String
    let part: DetailPart
    let item: Int64
    let call: String
    let cut: Bool
    let transcript: TranscriptState?
    var error = false
    var tool = ""
    /// How the input reads, when it reads as more than its source.
    var view: InputView?

    var body: some View {
        let hint: String? =
            !cut ? nil : transcript?.supportsDetail == true ? Strings.toolCutTap : Strings.toolTruncated
        let box = Group {
            if let view {
                ReadableBox(view: view, label: label, source: text, footnote: hint)
            } else {
                CodeBlock(code: text, label: label, error: error, footnote: hint)
            }
        }
        if let transcript {
            let open = {
                transcript.fullOutput = FullOutputRequest(
                    item: item, part: part, heading: label, call: call, error: error, inline: text, cut: cut,
                    tool: tool)
            }
            // VoiceOver keeps the box's parts (its Copy button too) and gets one
            // more button, over its foot, that opens it. Taps pass through it.
            box
                .contentShape(Rectangle())
                .onTapGesture(perform: open)
                .overlay(alignment: .bottom) {
                    Color.clear
                        .frame(height: 44)
                        .allowsHitTesting(false)
                        .accessibilityElement()
                        .accessibilityLabel(part == .toolInput ? Strings.openFullInput : Strings.openFullOutput)
                        .accessibilityAddTraits(.isButton)
                        .accessibilityAction(.default, open)
                        .accessibilityIdentifier(part == .toolInput ? "transcript.toolInput" : "transcript.toolOutput")
                }
        } else {
            box
        }
    }
}

extension View {
    /// Show the output a row asked to show whole (`TranscriptState.fullOutput`)
    /// in a sheet. On the thread screen, not in the row: new rows can push
    /// the row out of the list, and the sheet stays all the same.
    func fullOutputSheet(_ transcript: TranscriptState) -> some View {
        modifier(FullOutputSheet(transcript: transcript))
    }
}

private struct FullOutputSheet: ViewModifier {
    @Bindable var transcript: TranscriptState

    func body(content: Content) -> some View {
        content.sheet(item: $transcript.fullOutput) { request in
            FullOutputViewer(transcript: transcript, request: request)
        }
    }
}

/// A box whole. One that came cut short (from a Mac that sends the rest) is
/// fetched when it opens: loading, failed (with Retry), changed since (with
/// Load again), or its lines; its text is let go when it closes. Any other
/// shows what the phone has.
private struct FullOutputViewer: View {
    let transcript: TranscriptState
    let request: FullOutputRequest
    @Environment(\.dismiss) private var dismiss
    @State private var copied = false
    /// How the input reads (a diff, a checklist), once read; its source a tap away.
    @State private var readable: InputView?
    @State private var source = false

    private var fetch: Bool { request.cut && transcript.supportsDetail }

    var body: some View {
        let state = fetch ? transcript.details[DetailKey(item: request.item, part: request.part)]?.state : nil
        // What Copy copies: the whole once it's here, else what the phone has.
        let shown: String? =
            if !fetch { request.inline } else if case .ready(let text, _) = state { text } else { nil }
        NavigationStack {
            VStack(spacing: 0) {
                if !request.call.isBlank {
                    Text(request.call)
                        .font(.footnote)
                        .foregroundStyle(HalColors.textMuted)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 16)
                        .padding(.bottom, 8)
                }
                Divider()
                content(state).frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .background(HalColors.appBg)
            .navigationTitle(request.heading)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(Strings.close) { dismiss() } }
                if readable != nil {
                    ToolbarItem(placement: .topBarTrailing) {
                        Button(source ? Strings.toolFormatted : Strings.toolSource) { source.toggle() }
                            .accessibilityIdentifier("fullOutput.source")
                    }
                }
                if let shown {
                    ToolbarItem(placement: .primaryAction) {
                        Button(copied ? Strings.copied : Strings.copy, systemImage: copied ? "checkmark" : "doc.on.doc") {
                            Haptics.confirm()
                            UIPasteboard.general.string = shown
                            copied = true
                        }
                        .tint(copied ? HalColors.success : nil)
                        .task(id: copied) {
                            guard copied else { return }
                            try? await Task.sleep(for: .milliseconds(1500))
                            copied = false
                        }
                    }
                }
            }
        }
        .task(id: shown) {
            guard request.part == .toolInput, let shown else {
                readable = nil
                return
            }
            let tool = request.tool
            readable = await Task.detached { readToolInput(name: tool, input: shown) }.value
        }
        .onAppear { if fetch { load() } }
        .onDisappear { if fetch { transcript.releaseDetail(item: request.item, part: request.part) } }
    }

    private func load() { transcript.requestDetail(item: request.item, part: request.part) }

    @ViewBuilder private func content(_ state: DetailState?) -> some View {
        if !fetch, let view = readable, !source {
            ReadableViewer(view: view, note: nil)
        } else if !fetch {
            OutputLines(text: request.inline, note: request.cut ? Strings.toolTruncated : nil, error: request.error)
        } else {
            detail(state)
        }
    }

    @ViewBuilder private func detail(_ state: DetailState?) -> some View {
        switch state {
        case nil, .loading:
            VStack(spacing: 12) {
                ProgressView()
                Text(Strings.fullOutputLoading).foregroundStyle(HalColors.textMuted)
            }
            .padding(24)
        case .failed(let reason):
            message(Strings.fullOutputFailed(reason), action: Strings.retry)
        case .outdated:
            message(Strings.fullOutputChanged, action: Strings.fullOutputLoadAgain)
        case .ready(_, let truncated) where readable != nil && !source:
            if let readable { ReadableViewer(view: readable, note: truncated ? Strings.fullOutputRest : nil) }
        case .ready(let text, let truncated):
            OutputLines(text: text, note: truncated ? Strings.fullOutputRest : nil, error: request.error)
        }
    }

    private func message(_ text: String, action: String) -> some View {
        VStack(spacing: 12) {
            Text(text).multilineTextAlignment(.center).foregroundStyle(HalColors.textMuted)
            Button(action) { load() }
                .buttonStyle(.bordered)
                .frame(minHeight: 44)
        }
        .padding(24)
    }
}

/// Longest piece of a line drawn as one text: a log on one line would stall
/// a frame.
private let maxPiece = 2_000

/// `text` as lines in a lazy list, split off the main actor, under `note`
/// (why it ends early) if any.
private struct OutputLines: View {
    let text: String
    let note: String?
    let error: Bool
    @State private var lines: [String]?
    @Environment(\.dynamicTypeSize) private var typeSize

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
                    .accessibilityIdentifier("fullOutput.rest")
            }
            if let lines {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        ForEach(lines.indices, id: \.self) { i in
                            Text(verbatim: lines[i])
                                .font(.system(.footnote, design: .monospaced))
                                .foregroundStyle(error ? HalColors.danger : HalColors.text)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    .padding(12)
                    .textSelection(.enabled)
                }
                .background(HalColors.codeBg)
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task(id: text) {
            let text = text
            lines = await Task.detached { fullOutputPieces(text) }.value
        }
    }
}

/// `text`'s lines (split at any line end, \r\n included), each long one
/// cut into pieces of `maxPiece` characters at most.
func fullOutputPieces(_ text: String) -> [String] {
    var lines = text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
    if lines.count > 1, lines.last?.isEmpty == true { lines.removeLast() }
    var out: [String] = []
    for line in lines {
        var start = line.startIndex
        while true {
            let end = line.index(start, offsetBy: maxPiece, limitedBy: line.endIndex) ?? line.endIndex
            out.append(String(line[start..<end]))
            if end == line.endIndex { break }
            start = end
        }
    }
    return out
}
