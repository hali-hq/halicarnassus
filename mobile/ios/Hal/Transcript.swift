import SwiftUI

/// What a transcript row can ask its thread to do (the `ThreadModel`).
@MainActor
protocol TranscriptActions: AnyObject {
    /// Goes up each time an answer fails, so buttons disabled after a tap come back.
    var failures: Int { get }
    /// The turn end the user's own Stop caused, if any.
    var stoppedTurnEnd: Int64? { get }
    func answerPermission(item: Int64, allow: Bool, remember: Bool)
    func answerQuestion(item: Int64, answers: [AnswerInfo])
    /// A folder-gone notice's choice: move the thread to `folder`, or to its
    /// own folder (nil), which makes the worktree again.
    func moveToFolder(item: Int64, folder: String?)
    /// Why the Mac refused notice `item`'s choice, if it did.
    func folderError(item: Int64) -> String?
    /// An archived thread, read only: its approvals and questions can't be answered.
    var readOnly: Bool { get }
}

extension TranscriptActions {
    var readOnly: Bool { false }
    func moveToFolder(item: Int64, folder: String?) {}
    func folderError(item: Int64) -> String? { nil }
}

/// What a transcript list reads and asks of its thread: a live one's
/// `ThreadModel`, or an archived one's `ArchivedThreadModel`.
@MainActor
protocol TranscriptSource: TranscriptActions {
    var transcript: TranscriptState { get }
    var place: HeldPlace { get }
    func loadEarlier()
    func refreshStopped()
}

/// How a tool call's row draws: an archived thread's (`readOnly`) never
/// offers answers, its unanswered questions and approvals shown settled.
enum ToolRowKind: Equatable {
    case questionForm
    case questionsSettled
    case permissionCard
    case call
}

func toolRowKind(_ tool: ToolView, readOnly: Bool) -> ToolRowKind {
    if !tool.questions.isEmpty {
        return tool.answers.isEmpty && !readOnly ? .questionForm : .questionsSettled
    }
    if case .pending = tool.permission, !readOnly { return .permissionCard }
    return .call
}

/// One transcript item. It reads its `ItemBox`, so a streaming reply
/// redraws only this row.
struct TranscriptItemView: View {
    let box: ItemBox
    let actions: TranscriptActions
    let inRunningTurn: Bool

    var body: some View {
        let item = box.item
        Group {
            switch item.body {
            case .user(let text, let images, let sender, let fromOther):
                UserMessage(id: item.id, text: text, images: images, sender: sender, fromOther: fromOther)
                    .padding(.top, 6)
            case .assistant(let blocks, _, let images):
                VStack(alignment: .leading, spacing: 8) {
                    MarkdownView(blocks: blocks)
                    // The pictures it links to, so they show without tapping each link.
                    if !images.isEmpty { ThumbnailStrip(images: images) }
                }
                .padding(.vertical, 2)
                .accessibilityIdentifier("transcript.assistant")
            case .thinking(let text, let streaming):
                ThinkingRow(text: text, streaming: streaming)
            case .tool(let tool):
                if let card = tool.preview {
                    PreviewCard(card: card).padding(.vertical, 2)
                } else {
                    ToolRow(id: item.id, tool: tool, actions: actions, inRunningTurn: inRunningTurn)
                }
            case .turnEnd(let error, let subtype, let durationMs, let costUsd):
                TurnEndRow(
                    error: error, subtype: subtype, durationMs: durationMs, costUsd: costUsd,
                    at: item.at, stoppedByUser: actions.stoppedTurnEnd == item.id
                )
                .padding(.vertical, 4)
            case .notice(let text, _, true, _):
                DividerRow(text: text).padding(.vertical, 4)
            case .notice(let text, let error, false, let folderGone):
                NoticeRow(
                    id: item.id, text: text, error: error,
                    offer: actions.readOnly ? nil : folderGone, actions: actions
                )
            case .unknown:
                UnknownItemRow()
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 4)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// The header of a run of back-to-back tool calls, as the desktop's
/// `tool_group`: folded, the call count, the latest call and the run's
/// status, with the pictures its calls read or showed below; open, the
/// count above the calls.
struct ToolGroupHeaderView: View {
    let header: GroupHeader
    let running: Bool
    let onToggle: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Button {
                Haptics.click()
                onToggle()
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: header.folded ? "chevron.right" : "chevron.down")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(HalColors.textFaint)
                        .frame(width: 18)
                    Text(Strings.toolCalls(header.group.count))
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(HalColors.textMuted)
                        .lineLimit(1)
                        .fixedSize()
                    // The thoughts it hides: they're often what the agent planned (#593).
                    if header.folded && header.group.thoughts > 0 {
                        Text("·").font(.subheadline).foregroundStyle(HalColors.textFaint).accessibilityHidden(true)
                        Text(Strings.thoughts(header.group.thoughts))
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(HalColors.textMuted)
                            .lineLimit(1)
                            .fixedSize()
                    }
                    if header.folded, let tool = header.lastTool {
                        Text("·").font(.subheadline).foregroundStyle(HalColors.textFaint).accessibilityHidden(true)
                        ToolLabel(tool: tool, emphasized: false)
                        status
                        // Lines the status up with an open call's (left of its chevron).
                        Spacer().frame(width: 18)
                    } else {
                        Spacer(minLength: 0)
                    }
                }
                .frame(minHeight: 44)
                .padding(.horizontal, 4)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHint(header.folded ? Strings.expandCalls : Strings.collapseCalls)
            .accessibilityIdentifier("toolGroup")
            if header.folded && !header.images.isEmpty {
                ThumbnailStrip(images: header.images)
                    .padding(.leading, 26)
                    .padding(.bottom, 6)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 4)
    }

    @ViewBuilder private var status: some View {
        switch header.group.status {
        case .pending:
            HalPill(text: Strings.needsApproval, fg: HalColors.warning, bg: HalColors.warningSoft)
        case .failed:
            Image(systemName: "xmark").font(.system(size: 13, weight: .semibold))
                .foregroundStyle(HalColors.danger)
                .accessibilityLabel(Strings.toolFailed)
        case .running:
            if running && header.inLastTurn { PulsingDot(size: 8, color: HalColors.accent).frame(width: 8, height: 8) }
        case .ok:
            Image(systemName: "checkmark").font(.system(size: 13, weight: .semibold))
                .foregroundStyle(HalColors.success)
                .accessibilityLabel(Strings.toolSucceeded)
        }
    }
}

/// A call's icon and one line: a `hal` call's title and the words left
/// over, else the tool's name and its summary.
private struct ToolLabel: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    let tool: ToolView
    /// A call waiting for approval reads a shade darker.
    let emphasized: Bool

    var body: some View {
        let name = emphasized ? HalColors.text : HalColors.textMuted
        let summary = emphasized ? HalColors.textMuted : HalColors.textFaint
        HStack(spacing: 8) {
            if let call = tool.halCall {
                // The Mac's own command, as its row reads there.
                Image(systemName: "sparkles")
                    .font(.system(size: 14))
                    .foregroundStyle(HalColors.accent)
                    .frame(width: 17)
                (Text(call.title).foregroundColor(name)
                    + Text(call.detail.isEmpty ? "" : "  " + call.detail).font(.code(13, typeSize)).foregroundColor(summary))
                    .font(.subheadline.weight(.medium))
                    .lineLimit(1)
            } else {
                Image(systemName: toolIcon(tool.name))
                    .font(.system(size: 14))
                    .foregroundStyle(emphasized ? HalColors.textMuted : HalColors.textFaint)
                    .frame(width: 17)
                Text(tool.name)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(name)
                    .lineLimit(1)
                    .fixedSize()
                Text(tool.summary)
                    .font(.code(13, typeSize))
                    .foregroundStyle(summary)
                    .lineLimit(1)
                    .truncationMode(.tail)
            }
            Spacer(minLength: 0)
        }
    }
}

func toolIcon(_ name: String) -> String {
    switch name.lowercased() {
    case "bash", "shell", "exec": "terminal"
    case "read": "doc.text"
    case "edit", "write", "multiedit", "notebookedit": "pencil"
    case "grep", "glob", "search": "magnifyingglass"
    case "webfetch", "websearch": "globe"
    case "askuserquestion": "questionmark.circle"
    case "screenshot": "photo"
    default: "wrench.and.screwdriver"
    }
}

/// Lines a message from another thread, plugin or session shows before it folds.
private let foldedMessageLines = 6

private struct UserMessage: View {
    let id: Int64
    let text: String
    let images: [String]
    let sender: String?
    let fromOther: Bool
    @State private var expanded = false
    /// The text's height cut at `foldedMessageLines`, and in full.
    @State private var heights: (folded: CGFloat, full: CGFloat) = (0, 0)

    var body: some View {
        let folded = fromOther && !expanded
        // Measured, as the text wraps on this screen: more than fits is cut.
        let overflows = fromOther && heights.full > heights.folded + 1
        VStack(alignment: fromOther ? .leading : .trailing, spacing: 4) {
            if let sender {
                Text(sender)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(HalColors.textMuted)
                    .padding(.horizontal, 4)
            }
            if !images.isEmpty { ThumbnailStrip(images: images).padding(.bottom, 2) }
            if !text.isBlank {
                let bubble = fromOther ? HalColors.surface : HalColors.userBubble
                let fade = fromOther ? HalColors.surfaceOpaque : HalColors.userBubble
                let canTapExpand = folded && overflows
                let shape = RoundedRectangle(cornerRadius: HalRadii.sheet)
                let label = Text(text)
                    .font(.body)
                    .foregroundStyle(HalColors.text)
                    .lineLimit(folded ? foldedMessageLines : nil)
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height in
                        if folded { heights.folded = height }
                    }
                    .background(alignment: .top) {
                        if fromOther {
                            // The whole text, unseen, for its full height at this width.
                            Text(text)
                                .font(.body)
                                .fixedSize(horizontal: false, vertical: true)
                                .hidden()
                                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { heights.full = $0 }
                                .accessibilityHidden(true)
                        }
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .overlay(alignment: .bottom) {
                        if canTapExpand {
                            LinearGradient(
                                colors: [fade.opacity(0), fade], startPoint: .top, endPoint: .bottom
                            )
                            .frame(height: 24)
                            .allowsHitTesting(false)
                        }
                    }
                    .background(bubble, in: shape)
                    .clipShape(shape)
                    .overlay(shape.stroke(fromOther ? HalColors.accentSoft : HalColors.border))
                if canTapExpand {
                    label
                        .contentShape(shape)
                        .onTapGesture {
                            Haptics.click()
                            withAnimation(.easeOut(duration: 0.2)) { expanded = true }
                        }
                        .accessibilityIdentifier("transcript.user")
                } else {
                    label
                        .textSelection(.enabled)
                        .accessibilityIdentifier("transcript.user")
                }
                if overflows || (fromOther && expanded) {
                    Button {
                        Haptics.click()
                        withAnimation(.easeOut(duration: 0.2)) { expanded.toggle() }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: folded ? "chevron.down" : "chevron.up").font(.system(size: 11))
                            Text(folded ? Strings.showAll : Strings.collapseMessage).font(.caption)
                        }
                        .foregroundStyle(HalColors.textFaint)
                        .padding(.horizontal, 6)
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("transcript.showAll")
                }
            }
        }
        .padding(.leading, fromOther ? 0 : 48)
        .padding(.trailing, fromOther ? 48 : 0)
        .frame(maxWidth: .infinity, alignment: fromOther ? .leading : .trailing)
    }
}

private struct ThinkingRow: View {
    let text: String
    let streaming: Bool
    @State private var open = false

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Button {
                Haptics.click()
                open.toggle()
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "sparkle")
                        .font(.system(size: 13))
                    Text(streaming ? Strings.thinkingNow : Strings.thinking)
                        .font(.subheadline.weight(.medium))
                    Image(systemName: open ? "chevron.down" : "chevron.right")
                        .font(.system(size: 11, weight: .semibold))
                    if streaming { PulsingDot(size: 7, color: HalColors.accent).frame(width: 7, height: 7) }
                }
                .foregroundStyle(HalColors.textFaint)
                .frame(minHeight: 44)
                .padding(.horizontal, 4)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHint(open ? Strings.collapse : Strings.expand)
            if open && !text.isBlank {
                Text(text)
                    .font(.callout)
                    .foregroundStyle(HalColors.textMuted)
                    .textSelection(.enabled)
                    .padding(.leading, 12)
                    .overlay(alignment: .leading) { Rectangle().fill(HalColors.border).frame(width: 1) }
                    .padding(.leading, 10)
                    .padding(.vertical, 2)
            }
        }
    }
}

/// A tool call, as the desktop's: a flat row with its summary and status;
/// waiting for approval, an amber card with the buttons; a question, a card
/// of its own (answered, a quiet Q → A summary).
private struct ToolRow: View {
    let id: Int64
    let tool: ToolView
    let actions: TranscriptActions
    let inRunningTurn: Bool
    // Open while it waits for an answer, as on the Mac: approve seeing what
    // runs. Closes again once it's answered, here or elsewhere.
    @State private var open: Bool

    init(id: Int64, tool: ToolView, actions: TranscriptActions, inRunningTurn: Bool) {
        self.id = id
        self.tool = tool
        self.actions = actions
        self.inRunningTurn = inRunningTurn
        _open = State(initialValue: isPending(tool))
    }

    var body: some View {
        rows.onChange(of: isPending(tool)) { _, pending in open = pending }
    }

    @ViewBuilder private var rows: some View {
        let kind = toolRowKind(tool, readOnly: actions.readOnly)
        if kind == .questionForm {
            QuestionCard(id: id, tool: tool, actions: actions)
        } else if kind == .questionsSettled {
            AnsweredQuestions(tool: tool)
        } else if kind == .permissionCard, case .pending(let description, let canRemember) = tool.permission {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    Image(systemName: "checkmark.shield")
                        .font(.system(size: 14))
                        .foregroundStyle(HalColors.warning)
                    Text(Strings.permissionAsk(tool.name))
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(HalColors.text)
                }
                if let description, !description.isBlank {
                    Text(description).font(.footnote).foregroundStyle(HalColors.textMuted)
                }
                call(pending: true)
                PermissionButtons(
                    canRemember: canRemember, failures: actions.failures
                ) { allow, remember in
                    actions.answerPermission(item: id, allow: allow, remember: remember)
                }
            }
            .padding(12)
            .background(HalColors.warningCardBg, in: RoundedRectangle(cornerRadius: HalRadii.menu))
            .overlay(RoundedRectangle(cornerRadius: HalRadii.menu).stroke(HalColors.warning.opacity(0.35)))
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("transcript.permission")
        } else {
            call(pending: false)
        }
    }

    private func call(pending: Bool) -> some View {
        let denied = tool.permission == .denied
        let failed = tool.output?.error == true
        let succeeded = tool.output != nil && !failed && !denied
        let inFlight = tool.output == nil && inRunningTurn && !denied && !pending
        return VStack(alignment: .leading, spacing: 4) {
            Button {
                Haptics.click()
                withAnimation(.easeOut(duration: 0.18)) { open.toggle() }
            } label: {
                HStack(spacing: 8) {
                    ToolLabel(tool: tool, emphasized: pending)
                    if denied {
                        HalPill(text: Strings.permissionDenied, fg: HalColors.danger, bg: HalColors.danger.opacity(0.12))
                    } else if failed {
                        Image(systemName: "xmark").font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(HalColors.danger)
                            .accessibilityLabel(Strings.toolFailed)
                    } else if succeeded {
                        Image(systemName: "checkmark").font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(HalColors.success)
                            .accessibilityLabel(Strings.toolSucceeded)
                    } else if inFlight {
                        PulsingDot(size: 8, color: HalColors.accent).frame(width: 8, height: 8)
                    }
                    Image(systemName: open ? "chevron.down" : "chevron.right")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(pending ? HalColors.textMuted : HalColors.textFaint)
                        .frame(width: 18)
                }
                .frame(minHeight: 44)
                .padding(.horizontal, 4)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHint(open ? Strings.collapse : Strings.expand)
            .accessibilityIdentifier("transcript.tool")
            if !tool.images.isEmpty {
                ThumbnailStrip(images: tool.images).padding(.leading, 22).padding(.bottom, 6)
            }
            if tool.steps > 0, !open {
                StepsLine(steps: tool.steps, last: tool.lastStep).padding(.leading, 26).padding(.bottom, 4)
            }
            if open {
                ToolDetails(tool: tool, item: id, transcript: liveTranscript(actions))
                    .padding(.leading, 22).padding(.vertical, 4)
            }
        }
    }
}

private func isPending(_ tool: ToolView) -> Bool {
    if case .pending = tool.permission { true } else { false }
}

/// An item kind this app is too old to draw (a newer Mac sent it): a quiet
/// line, not a gap.
private struct UnknownItemRow: View {
    var body: some View {
        Label(Strings.itemUnknown, systemImage: "info.circle")
            .font(.caption)
            .foregroundStyle(HalColors.textFaint)
            .padding(.horizontal, 4)
            .padding(.vertical, 4)
            .accessibilityIdentifier("transcript.unknown")
    }
}

/// Lines of a `hal` call's command line before it's cut, as on the Mac.
private let commandMaxLines = 40

private struct ToolDetails: View {
    let tool: ToolView
    var item: Int64 = 0
    var transcript: TranscriptState?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let call = tool.halCall {
                // Blank only when an older Mac sent neither input nor summary.
                if !call.commandLine.isBlank {
                    CodeBlock(code: call.commandLine, label: Strings.toolCommand, wrap: true, maxLines: commandMaxLines)
                }
            } else if !tool.input.isBlank {
                ToolBox(
                    text: tool.input, label: Strings.toolInput, part: .toolInput, item: item, call: tool.summary,
                    cut: tool.inputTruncated, transcript: transcript, tool: tool.name, view: tool.inputView)
            }
            if tool.steps > 0, let transcript, transcript.supportsDetail {
                SubSteps(item: item, transcript: transcript)
            }
            if let output = tool.output {
                if let report = output.report {
                    AgentReport(blocks: report)
                } else if !output.text.isBlank || output.truncated {
                    ToolBox(
                        text: output.text, label: output.error ? Strings.toolError : Strings.toolOutput,
                        part: .toolOutput, item: item, call: tool.summary, cut: output.truncated,
                        transcript: transcript, error: output.error)
                } else {
                    // As on the Mac, so an open row doesn't look broken.
                    Text(Strings.toolNoOutput).font(.caption2).foregroundStyle(HalColors.textFaint)
                }
            }
        }
    }
}

private struct PermissionButtons: View {
    let canRemember: Bool
    let failures: Int
    let onAnswer: (_ allow: Bool, _ remember: Bool) -> Void
    /// Answered: disabled until the Mac's update replaces the card (or the answer fails).
    @State private var answeredAt: Int?

    var body: some View {
        let answered = answeredAt == failures
        // Side by side when they fit (large text stacks them).
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 8) {
                Spacer(minLength: 0)
                buttons(answered)
            }
            VStack(alignment: .trailing, spacing: 6) { buttons(answered) }
                .frame(maxWidth: .infinity, alignment: .trailing)
        }
        .font(.subheadline)
        .disabled(answered)
        // Answered: every button reads as done, not just Allow.
        .opacity(answered ? 0.55 : 1)
    }

    @ViewBuilder private func buttons(_ answered: Bool) -> some View {
        Button {
            Haptics.reject()
            answer(false, false)
        } label: {
            Text(Strings.permissionDeny)
                .foregroundStyle(HalColors.textMuted)
                .padding(.horizontal, 12)
                .frame(minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("permission.deny")
        if canRemember {
            Button {
                Haptics.confirm()
                answer(true, true)
            } label: {
                Text(Strings.permissionAlways)
                    .foregroundStyle(HalColors.text)
                    .padding(.horizontal, 12)
                    .frame(minHeight: 44)
                    .background(HalColors.menuBg, in: RoundedRectangle(cornerRadius: HalRadii.control))
                    .overlay(RoundedRectangle(cornerRadius: HalRadii.control).stroke(HalColors.borderStrong))
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("permission.always")
        }
        Button {
            Haptics.confirm()
            answer(true, false)
        } label: {
            let shape = RoundedRectangle(cornerRadius: HalRadii.control, style: .continuous)
            Text(Strings.permissionAllow)
                .fontWeight(.semibold)
                .foregroundStyle(answered ? HalColors.textFaint : HalColors.onAccent)
                .padding(.horizontal, 16)
                .frame(minHeight: 44)
                .background(answered ? .clear : HalColors.accent, in: shape)
                .overlay(shape.strokeBorder(answered ? HalColors.border : .clear, lineWidth: 1))
                .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("permission.allow")
    }

    private func answer(_ allow: Bool, _ remember: Bool) {
        answeredAt = failures
        onAnswer(allow, remember)
    }
}

/// A folder-gone notice's choices, labelled as on the Mac: "Continue in …"
/// secondary, "Recreate worktree" primary. `onPick` gets the folder to move
/// to, or nil for the thread's own (making the worktree again).
private struct FolderGoneButtons: View {
    let offer: FolderGoneView
    let failures: Int
    let onPick: (String?) -> Void
    /// Picked: disabled until the Mac's update replaces the card (or it says no).
    @State private var pickedAt: Int?

    var body: some View {
        let picked = pickedAt == failures
        // Side by side when they fit (a long folder name or large text stacks them).
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 8) {
                Spacer(minLength: 0)
                buttons(picked)
            }
            VStack(alignment: .trailing, spacing: 6) { buttons(picked) }
                .frame(maxWidth: .infinity, alignment: .trailing)
        }
        .font(.subheadline)
        .disabled(picked)
        .opacity(picked ? 0.55 : 1)
    }

    @ViewBuilder private func buttons(_ picked: Bool) -> some View {
        if let to = offer.continueIn, let label = offer.continueLabel {
            Button {
                Haptics.confirm()
                pick(to)
            } label: {
                // A long folder name is cut short, as on the Mac.
                let shape = RoundedRectangle(cornerRadius: HalRadii.control, style: .continuous)
                Text(label)
                    .lineLimit(2)
                    .multilineTextAlignment(.center)
                    .foregroundStyle(HalColors.text)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .frame(minHeight: 44)
                    .background(HalColors.menuBg, in: shape)
                    .overlay(shape.strokeBorder(HalColors.borderStrong, lineWidth: 1))
                    .contentShape(shape)
            }
            .buttonStyle(.plain)
            .accessibilityHint(to)
            .accessibilityIdentifier("folderGone.continue")
        }
        if offer.recreate != nil {
            Button {
                Haptics.confirm()
                pick(nil)
            } label: {
                let shape = RoundedRectangle(cornerRadius: HalRadii.control, style: .continuous)
                Text(Strings.folderGoneRecreate)
                    .fontWeight(.semibold)
                    .multilineTextAlignment(.center)
                    .foregroundStyle(picked ? HalColors.textFaint : HalColors.onAccent)
                    .padding(.horizontal, 16)
                    .padding(.vertical, 8)
                    .frame(minHeight: 44)
                    .background(picked ? .clear : HalColors.accent, in: shape)
                    .overlay(shape.strokeBorder(picked ? HalColors.border : .clear, lineWidth: 1))
                    .contentShape(shape)
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("folderGone.recreate")
        }
    }

    private func pick(_ folder: String?) {
        pickedAt = failures
        onPick(folder)
    }
}

/// The agent's questions: a sand card, an option card per choice, and
/// "Something else" to write one's own.
private struct QuestionCard: View {
    let id: Int64
    let tool: ToolView
    let actions: TranscriptActions
    @State private var chosen: [Int: Set<String>] = [:]
    @State private var other: [Int: Bool] = [:]
    @State private var otherText: [Int: String] = [:]
    @State private var sentAt: Int?
    @State private var openDetails = false

    var body: some View {
        let questions = tool.questions
        let hasDetails = !tool.input.isBlank || tool.output != nil
        let answers = questions.enumerated().map { q, question in
            let own = other[q] == true ? (otherText[q] ?? "").trimmingCharacters(in: .whitespacesAndNewlines) : ""
            let parts = question.options.map(\.label).filter { chosen[q, default: []].contains($0) }
                + (own.isEmpty ? [] : [own])
            return AnswerInfo(question: question.question, answer: parts.joined(separator: ", "))
        }
        let sent = sentAt == actions.failures
        VStack(alignment: .leading, spacing: 12) {
            Button {
                if hasDetails { withAnimation(.easeOut(duration: 0.18)) { openDetails.toggle() } }
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: "questionmark.circle")
                        .font(.system(size: 14))
                        .foregroundStyle(HalColors.accent)
                    Text(questions.count == 1 ? Strings.questionOne : Strings.questionMany)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(HalColors.text)
                    Spacer(minLength: 0)
                    if hasDetails {
                        Image(systemName: openDetails ? "chevron.down" : "chevron.right")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(HalColors.textMuted)
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(!hasDetails)
            if !tool.images.isEmpty { ThumbnailStrip(images: tool.images) }
            if openDetails && hasDetails { ToolDetails(tool: tool) }
            ForEach(Array(questions.enumerated()), id: \.offset) { q, question in
                VStack(alignment: .leading, spacing: 6) {
                    if !question.header.isBlank || question.multiSelect {
                        HStack(spacing: 8) {
                            if !question.header.isBlank {
                                HalPill(text: question.header, fg: HalColors.textMuted, bg: HalColors.surfaceHover)
                            }
                            if question.multiSelect {
                                Text(Strings.questionChooseAny).font(.caption2).foregroundStyle(HalColors.textMuted)
                            }
                        }
                    }
                    Text(question.question)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(HalColors.text)
                    ForEach(Array(question.options.enumerated()), id: \.offset) { _, option in
                        let selected = chosen[q, default: []].contains(option.label)
                        OptionRow(
                            label: option.label, description: option.description, selected: selected,
                            multi: question.multiSelect
                        ) {
                            if question.multiSelect {
                                if selected {
                                    chosen[q, default: []].remove(option.label)
                                } else {
                                    chosen[q, default: []].insert(option.label)
                                }
                            } else {
                                other[q] = false
                                chosen[q] = [option.label]
                            }
                        }
                    }
                    let writing = other[q] == true
                    OptionRow(
                        label: Strings.questionOther, description: "", selected: writing, multi: question.multiSelect
                    ) {
                        other[q] = !writing || !question.multiSelect
                        if !question.multiSelect { chosen[q] = [] }
                    }
                    if writing {
                        TextField(
                            Strings.questionOtherHint,
                            text: Binding(get: { otherText[q] ?? "" }, set: { otherText[q] = $0 }), axis: .vertical
                        )
                        .font(.callout)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 10)
                        .background(HalColors.appBg, in: RoundedRectangle(cornerRadius: HalRadii.control))
                        .overlay(RoundedRectangle(cornerRadius: HalRadii.control).stroke(HalColors.borderStrong))
                        .accessibilityIdentifier("question.other")
                    }
                }
            }
            let ready = !sent && answers.allSatisfy { !$0.answer.isEmpty }
            HStack {
                Spacer()
                Button {
                    Haptics.confirm()
                    sentAt = actions.failures
                    actions.answerQuestion(item: id, answers: answers)
                } label: {
                    let shape = RoundedRectangle(cornerRadius: HalRadii.control, style: .continuous)
                    Text(Strings.questionSubmit)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(ready ? HalColors.onAccent : HalColors.textFaint)
                        .padding(.horizontal, 16)
                        .frame(minHeight: 44)
                        .background(ready ? HalColors.accent : .clear, in: shape)
                        .overlay(shape.strokeBorder(ready ? .clear : HalColors.border, lineWidth: 1))
                        .contentShape(shape)
                }
                .buttonStyle(.plain)
                .disabled(!ready)
                .accessibilityIdentifier("question.submit")
            }
        }
        .padding(12)
        .background(HalColors.accentCardBg, in: RoundedRectangle(cornerRadius: HalRadii.menu))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.menu).stroke(HalColors.accent.opacity(0.4)))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("transcript.question")
    }
}

private struct OptionRow: View {
    let label: String
    let description: String
    let selected: Bool
    let multi: Bool
    let onTap: () -> Void

    var body: some View {
        Button {
            Haptics.click()
            onTap()
        } label: {
            HStack(spacing: 10) {
                Image(
                    systemName: multi
                        ? (selected ? "checkmark.square.fill" : "square")
                        : (selected ? "largecircle.fill.circle" : "circle")
                )
                .font(.system(size: 18))
                .foregroundStyle(selected ? HalColors.accent : HalColors.borderStrong)
                VStack(alignment: .leading, spacing: 2) {
                    Text(label).font(.callout).foregroundStyle(HalColors.text)
                    if !description.isBlank {
                        Text(description).font(.footnote).foregroundStyle(HalColors.textMuted)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .frame(minHeight: 48)
            .background(selected ? HalColors.surface : HalColors.appBg, in: RoundedRectangle(cornerRadius: HalRadii.control))
            .overlay(
                RoundedRectangle(cornerRadius: HalRadii.control).stroke(selected ? HalColors.accent : HalColors.border)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier("question.option")
    }
}

/// Answered questions: a quiet Q → A summary, with the details to open.
private struct AnsweredQuestions: View {
    let tool: ToolView
    @State private var openDetails = false

    var body: some View {
        let hasDetails = !tool.input.isBlank || tool.output != nil
        VStack(alignment: .leading, spacing: 4) {
            Button {
                if hasDetails {
                    Haptics.click()
                    withAnimation(.easeOut(duration: 0.18)) { openDetails.toggle() }
                }
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: "questionmark.circle").font(.system(size: 12))
                        .foregroundStyle(HalColors.textFaint)
                    Text(tool.answers.isEmpty ? Strings.questionUnanswered : Strings.questionAnswered)
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(HalColors.textMuted)
                    Spacer(minLength: 0)
                    if hasDetails {
                        Image(systemName: openDetails ? "chevron.down" : "chevron.right")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(HalColors.textFaint)
                    }
                }
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(!hasDetails)
            // Never answered (an archived thread's): what it asked.
            if tool.answers.isEmpty {
                ForEach(Array(tool.questions.enumerated()), id: \.offset) { _, question in
                    Text(question.question)
                        .font(.callout)
                        .foregroundStyle(HalColors.textMuted)
                        .padding(.leading, 22)
                }
            }
            ForEach(Array(tool.answers.enumerated()), id: \.offset) { _, answer in
                VStack(alignment: .leading, spacing: 1) {
                    Text(answer.question).font(.footnote).foregroundStyle(HalColors.textFaint)
                    Text(answer.answer).font(.callout).foregroundStyle(HalColors.text)
                }
                .padding(.leading, 22)
            }
            if !tool.images.isEmpty { ThumbnailStrip(images: tool.images).padding(.leading, 22).padding(.top, 4) }
            if openDetails && hasDetails { ToolDetails(tool: tool).padding(.leading, 22).padding(.top, 4) }
        }
        .padding(4)
        .accessibilityIdentifier("transcript.answered")
    }
}

private struct TurnEndRow: View {
    let error: Bool
    let subtype: String
    let durationMs: Int64?
    let costUsd: Double?
    let at: Int64?
    let stoppedByUser: Bool

    var body: some View {
        // Labels and colour as on the Mac: a stop (the user's, or an interrupted
        // run) isn't a failure, so only other errors are red.
        let stopped = subtype == "interrupted" || subtype == "error_during_execution" || stoppedByUser
        let failed = error && !stopped
        let label: String =
            if stopped {
                Strings.turnStopped
            } else if failed && subtype == "error_max_turns" {
                Strings.turnMaxTurns
            } else if failed {
                Strings.turnFailed
            } else {
                Strings.turnWorked
            }
        let lead = durationMs.map { Strings.turnLasted(label, formatDuration($0)) } ?? label
        let cost = costUsd.flatMap { $0 > 0 ? String(format: "$%.4f", locale: Locale(identifier: "en_US_POSIX"), $0) : nil }
        let when = at.flatMap { $0 > 0 ? transcriptTime($0) : nil }
        let parts = [lead, cost, when].compactMap { $0 }
        HStack(spacing: 10) {
            Rectangle().fill(HalColors.borderStrong).frame(width: 16, height: 1)
            Text(parts.joined(separator: " · "))
                .font(.caption)
                .foregroundStyle(failed ? HalColors.danger : HalColors.textFaint)
                .fixedSize(horizontal: false, vertical: true)
                .layoutPriority(1)
                .accessibilityIdentifier("transcript.turnEnd")
            Rectangle().fill(HalColors.border).frame(height: 1)
        }
    }
}

/// "3.2s", "42s", "2m 5s", as the desktop writes a turn's length.
func formatDuration(_ ms: Int64) -> String {
    if ms < 10_000 { return String(format: "%.1fs", Double(ms) / 1000) }
    let seconds = ms / 1000
    return seconds < 60 ? "\(seconds)s" : "\(seconds / 60)m \(seconds % 60)s"
}

/// Where the thread moved to another account or provider, as a line
/// across the transcript like a turn's end.
private struct DividerRow: View {
    let text: String

    var body: some View {
        HStack(spacing: 10) {
            Rectangle().fill(HalColors.borderStrong).frame(width: 16, height: 1)
            Text(text)
                .font(.caption)
                .foregroundStyle(HalColors.textFaint)
                .fixedSize(horizontal: false, vertical: true)
                .layoutPriority(1)
                .accessibilityIdentifier("transcript.divider")
            Rectangle().fill(HalColors.border).frame(height: 1)
        }
    }
}

private struct NoticeRow: View {
    let id: Int64
    let text: String
    let error: Bool
    /// The folder-gone choices under it, if it offers any: then it's a
    /// card, like a permission prompt's.
    let offer: FolderGoneView?
    let actions: TranscriptActions

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Image(systemName: error ? "exclamationmark.circle" : "info.circle")
                    .font(.system(size: 14))
                    .foregroundStyle(error ? HalColors.danger : HalColors.textMuted)
                    .accessibilityHidden(true)
                Text(text).font(.callout).foregroundStyle(HalColors.text).textSelection(.enabled)
                Spacer(minLength: 0)
            }
            if let offer {
                FolderGoneButtons(offer: offer, failures: actions.failures) { folder in
                    actions.moveToFolder(item: id, folder: folder)
                }
                if let reason = actions.folderError(item: id) {
                    Text(Strings.folderGoneRefused(reason))
                        .font(.footnote)
                        .foregroundStyle(HalColors.danger)
                        .accessibilityIdentifier("folderGone.error")
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, offer == nil ? 8 : 12)
        .background(error ? HalColors.dangerCardBg : HalColors.surface, in: RoundedRectangle(cornerRadius: radius))
        .overlay(
            RoundedRectangle(cornerRadius: radius)
                .stroke(error ? HalColors.danger.opacity(0.3) : HalColors.border))
    }

    /// A card with buttons has a prompt's corners.
    private var radius: CGFloat {
        offer == nil ? HalRadii.card : HalRadii.menu
    }
}
