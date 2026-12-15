import SwiftUI

// The composer's model and context controls, and their sheets (Android's
// `ComposerMeta.kt`, T-nzce).

// Labels, as the desktop composer writes them (unit-tested).

/// A compact token count, as the desktop's: 980, 21.1k, 967k, 1M, 1.5M.
func formatTokens(_ tokens: Int64) -> String {
    func oneDecimal(_ n: Double) -> String {
        let s = String(format: "%.1f", n)
        return s.hasSuffix(".0") ? String(s.dropLast(2)) : s
    }
    switch tokens {
    case ..<1_000: return String(max(tokens, 0))
    case ..<100_000: return "\(oneDecimal(Double(tokens) / 1e3))k"
    case ..<1_000_000: return "\(tokens / 1_000)k"
    default: return "\(oneDecimal(Double(tokens) / 1e6))M"
    }
}

/// "xhigh" → "Extra high", "medium" → "Medium".
func effortLabel(_ effort: String) -> String {
    switch effort {
    case "xhigh": "Extra high"
    case "max": "Max"
    default: effort.prefix(1).uppercased() + effort.dropFirst()
    }
}

/// The model chip's text: "Opus 5.5 · Medium", or the name alone for a model without effort.
func modelChipLabel(_ name: String?, effort: String?, fallback: String) -> String {
    let model = name.flatMap { $0.isBlank ? nil : $0 } ?? fallback
    guard let effort, !effort.isBlank else { return model }
    return "\(model) · \(effortLabel(effort))"
}

/// A whole percentage of the window, 0 to 100.
func contextPercent(_ fraction: Float) -> Int { Int((min(max(fraction, 0), 1) * 100).rounded()) }

/// One slice's share of the window: "12%", or "<1%" for a sliver; "0%" without a window.
func shareLabel(_ tokens: Int64, max: Int64) -> String {
    guard max > 0 else { return "0%" }
    let p = Double(tokens) / Double(max) * 100
    return tokens > 0 && p < 1 ? "<1%" : "\(Int(p.rounded()))%"
}

/// Whether `model` is the one the thread runs (by the id the Mac lists it under).
/// On its account, when Claude's models are listed per account.
func isCurrentModel(_ thread: ThreadInfo, _ model: ModelInfo) -> Bool {
    model.value == (thread.modelId ?? thread.model) && (model.account == nil || model.account?.id == thread.account?.id)
}

/// The account choosing `model` moves the thread to, if another than its own.
/// On another provider the same id is another account, so it goes along.
func accountChange(_ thread: ThreadInfo, _ model: ModelInfo) -> String? {
    guard let id = model.account?.id, id != thread.account?.id || model.provider != thread.provider else {
        return nil
    }
    return id
}

/// Whether choosing `model` moves a started thread to another account, so
/// the sheet asks first, as on the desktop.
func movesAccount(_ thread: ThreadInfo, _ model: ModelInfo) -> Bool {
    thread.started && thread.account != nil && model.provider == thread.provider
        && accountChange(thread, model) != nil
}

/// Whether choosing `model` asks first: a handover, or a move to another account.
func asksFirst(_ thread: ThreadInfo, _ model: ModelInfo) -> Bool {
    needsHandover(thread, model) || movesAccount(thread, model)
}

/// Whether switching `thread` to `model` hands it over to another provider,
/// so the sheet asks first: a thread that has had a session, on a provider
/// other than the model's. An older Mac says no provider: no question, and
/// the Mac's refusal of the switch shows.
func needsHandover(_ thread: ThreadInfo, _ model: ModelInfo) -> Bool {
    guard thread.started, let provider = thread.provider else { return false }
    return provider != model.provider
}

/// The thread's effort if `model` takes it; nil lets the Mac pick.
func keptEffort(_ thread: ThreadInfo, _ model: ModelInfo) -> String? {
    thread.effort.flatMap { model.effortLevels.contains($0) ? $0 : nil }
}

/// The model sheet's question before handing a thread to another provider.
struct HandoverQuestion {
    let to: ModelInfo
    /// Not a handover but a move to `to`'s account; `running`: it stops the reply.
    var move = false
    var running = false
    /// The Mac hasn't answered the handover yet.
    let busy: Bool
    let onConfirm: () -> Void
    let onCancel: () -> Void
}

/// The models by provider, then account and group where they have them,
/// under one heading each ("Claude Code · Work", "Pi · OpenRouter"), in the
/// Mac's order.
func byProvider(_ models: [ModelInfo]) -> [(provider: String, models: [ModelInfo])] {
    var out: [(provider: String, models: [ModelInfo])] = []
    for model in models {
        let key = [model.provider, model.account?.name, model.group]
            .compactMap { $0 }
            .joined(separator: " · ")
        if let at = out.firstIndex(where: { $0.provider == key }) {
            out[at].models.append(model)
        } else {
            out.append((key, [model]))
        }
    }
    return out
}

/// The icon a provider heading shows: its models' provider's, else the
/// neutral `bot` (an older Mac).
func providerIcon(_ models: [ModelInfo]) -> String {
    models.lazy.compactMap(\.icon).first ?? "bot"
}

/// Calm until auto-compaction (or the limit) gets close, as on the desktop.
private func levelColor(_ level: ContextLevel) -> Color {
    switch level {
    case .calm: HalColors.textMuted
    case .warning: HalColors.warning
    case .danger: HalColors.danger
    }
}

/// A stable color per context category, from the chart series as the
/// desktop picks them; unknown ones take the rest by position.
private func categoryColor(_ id: String, _ ix: Int) -> Color {
    let slot =
        switch id {
        case "messages": 0
        case "system_tools": 1
        case "mcp_tools": 6
        case "custom_agents": 2
        case "memory_files": 3
        case "skills": 5
        case "system_prompt": 7
        default: [4, 2, 3, 6][ix % 4]
        }
    return HalColors.series[slot % HalColors.series.count]
}

// Toolbar controls

/// The model (and effort) in the composer's toolbar; tap to switch. Where
/// "Opus 5.5 · Medium" doesn't fit, the model's name alone: the effort gives
/// way before the name is cut.
struct ModelChip: View {
    let name: String?
    let effort: String?
    /// The Claude account it runs on, whose initials follow the arrow.
    var account: AccountInfo?
    let action: () -> Void

    var body: some View {
        let full = modelChipLabel(name, effort: effort, fallback: Strings.modelDefault)
        let short = modelChipLabel(name, effort: nil, fallback: Strings.modelDefault)
        let hint = Strings.modelHint(full) + (account.map { ". " + Strings.accountHint($0.name) } ?? "")
        ToolbarChip(hint: hint, action: action) {
            ViewThatFits(in: .horizontal) {
                label(full)
                label(short)
            }
            Image(systemName: "chevron.down")
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(HalColors.textFaint)
            if let account { AccountBadge(initials: account.initials).padding(.leading, 2) }
        }
        .accessibilityIdentifier("composer.model")
    }

    private func label(_ text: String) -> some View {
        Text(text)
            .font(.subheadline.weight(.medium))
            .foregroundStyle(HalColors.textMuted)
            .lineLimit(1)
            .truncationMode(.tail)
    }
}

/// A Claude account's initials in a small chip, as the desktop's composer draws them.
struct AccountBadge: View {
    let initials: String

    var body: some View {
        Text(initials)
            .font(.caption2.weight(.medium))
            .foregroundStyle(HalColors.accent)
            .lineLimit(1)
            .padding(.horizontal, 5)
            .padding(.vertical, 1)
            .frame(minWidth: 22)
            .background(HalColors.accentSoft, in: RoundedRectangle(cornerRadius: 5))
            .fixedSize()
    }
}

/// How full the context window is: a ring filling clockwise from 12
/// o'clock, neutral, then amber and red near auto-compaction. Tap for the
/// breakdown.
struct ContextRing: View {
    let context: ContextInfo
    let action: () -> Void

    var body: some View {
        let percent = contextPercent(context.fraction)
        let fill = levelColor(context.level)
        let sweep = Double(min(max(context.fraction, 0), 1))
        Button(action: action) {
            ZStack {
                Circle().stroke(HalColors.border, lineWidth: 2.5)
                if sweep > 0 {
                    Circle()
                        .trim(from: 0, to: max(sweep, 6.0 / 360))
                        .stroke(fill, style: StrokeStyle(lineWidth: 2.5, lineCap: .round))
                        .rotationEffect(.degrees(-90))
                }
                Text("\(percent)")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(context.level == .calm ? HalColors.textMuted : fill)
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
            }
            .frame(width: 30, height: 30)
            .frame(width: 44, height: 44)
            .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(Strings.contextHint(percent))
        .accessibilityIdentifier("composer.context")
    }
}

// Sheets

/// A heading at the top of a sheet.
struct SheetHeading: View {
    let text: String

    var body: some View {
        Text(text)
            .font(.title3.weight(.semibold))
            .foregroundStyle(HalColors.text)
            .accessibilityAddTraits(.isHeader)
    }
}

/// A choice in a sheet: its name, a line or two on what it does, and a
/// check when chosen.
struct SheetOptionRow: View {
    let title: String
    let description: String
    let selected: Bool
    var titleColor: Color = HalColors.text
    let action: () -> Void

    var body: some View {
        Button {
            Haptics.click()
            action()
        } label: {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(title).font(.body).foregroundStyle(titleColor).lineLimit(1)
                    if !description.isBlank {
                        Text(description).font(.footnote).foregroundStyle(HalColors.textFaint).lineLimit(2)
                    }
                }
                Spacer(minLength: 0)
                if selected {
                    Image(systemName: "checkmark").font(.body.weight(.semibold)).foregroundStyle(HalColors.accent)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .frame(minHeight: 56)
            .background(selected ? HalColors.accentSoft : .clear, in: RoundedRectangle(cornerRadius: HalRadii.control))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// Switch a model and effort, as the desktop composer's model menu.
/// `models`: the Mac's for the folder, nil while they're read (Retry reads
/// them again). `selected` says which is chosen; `effortLevels` and
/// `effort` are the chosen model's.
struct ModelSheet: View {
    let selected: (ModelInfo) -> Bool
    let modelName: String?
    let effortLevels: [String]
    let effort: String?
    let models: [ModelInfo]?
    let error: String?
    let onRetry: () -> Void
    let onModel: (ModelInfo) -> Void
    let onEffort: (String) -> Void
    /// Asking whether to hand the thread over: shown instead of the list.
    var handover: HandoverQuestion?

    /// Draws each provider heading's icon; none: no icons.
    @Environment(\.halMachine) private var machine

    /// VoiceOver's place: the heading of whichever the sheet shows.
    @AccessibilityFocusState private var headingFocused: Bool
    /// How tall the question is with nothing in its way: the sheet's height while it asks.
    @State private var questionHeight: CGFloat = 0
    /// The list's height (half or full), the question's, and the list's
    /// again on the way back.
    @State private var detent: PresentationDetent = .medium
    @State private var listDetent: PresentationDetent = .medium

    /// Bottom padding, part of the sheet's height.
    private static let bottomPadding: CGFloat = 12

    var body: some View {
        Group {
            if let handover {
                HandoverView(question: handover, error: error) { height in
                    // The height and the detent change together, so the sheet doesn't jump.
                    questionHeight = height
                    if let question = questionDetent { detent = question }
                }
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            } else {
                list
            }
        }
        .padding(.horizontal, 16)
        .padding(.bottom, Self.bottomPadding)
        .background(HalColors.menuBg)
        .presentationDetents(detents, selection: $detent)
        // Where the list is (half or full), to go back to after a question.
        .onChange(of: detent) { _, detent in
            if handover == nil, detent == .medium || detent == .large { listDetent = detent }
        }
        // Back to the list: where it was before, and VoiceOver on its heading.
        // The next question is measured afresh (no flash of this one's height).
        .onChange(of: handover == nil) { _, listed in
            guard listed else { return }
            questionHeight = 0
            detent = listDetent
            focusSoon($headingFocused)
        }
        .presentationDragIndicator(.visible)
        .presentationBackground(HalColors.menuBg)
        // A container, so its rows and buttons keep their own identifiers.
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("sheet.model")
        // A handover's answer shows in the question: no swiping it away meanwhile.
        .interactiveDismissDisabled(handover?.busy ?? false)
    }

    /// The question's height once measured (a sheet taller than the screen
    /// stops at full height, and the question scrolls).
    private var questionDetent: PresentationDetent? {
        guard handover != nil, questionHeight > 0 else { return nil }
        // Rounded up, with a point to spare: the sheet's frame is pixel-rounded,
        // and a hair short would make the question take its scrolling form.
        return .height(questionHeight.rounded(.up) + Self.bottomPadding + 1)
    }

    private var detents: Set<PresentationDetent> {
        questionDetent.map { [$0] } ?? [.medium, .large]
    }

    @ViewBuilder private var list: some View {
        // No model yet (they're coming, or didn't): no effort to speak of.
        let showEffort = !(models == nil && modelName == nil && effortLevels.isEmpty)
        VStack(alignment: .leading, spacing: 8) {
            SheetHeading(text: Strings.modelTitle).padding(.top, 20)
                .accessibilityFocused($headingFocused)
            if let error {
                Text(models == nil ? Strings.modelsFailed(error) : error)
                    .font(.callout)
                    .foregroundStyle(HalColors.danger)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    if let models {
                        let groups = byProvider(models)
                        ForEach(groups, id: \.provider) { group in
                            if groups.count > 1 {
                                HStack(spacing: 6) {
                                    if let machine {
                                        MacIcon(
                                            machine: machine, name: providerIcon(group.models), size: 14,
                                            tint: HalColors.textFaint, bot: true)
                                            .accessibilityHidden(true)
                                    }
                                    Text(group.provider)
                                        .font(.subheadline.weight(.medium))
                                        .foregroundStyle(HalColors.textFaint)
                                }
                                .padding(.leading, 4)
                                .padding(.top, 8)
                                .padding(.bottom, 4)
                            }
                            ForEach(group.models, id: \.value) { model in
                                let isSelected = selected(model)
                                SheetOptionRow(
                                    title: model.displayName, description: "", selected: isSelected
                                ) {
                                    // Already on it: nothing to ask the Mac.
                                    if !isSelected { onModel(model) }
                                }
                                .accessibilityIdentifier("model.option")
                            }
                        }
                    } else if error != nil {
                        Button {
                            Haptics.click()
                            onRetry()
                        } label: {
                            Text(Strings.modelsRetry)
                                .font(.callout.weight(.medium))
                                .foregroundStyle(HalColors.accent)
                                .frame(minHeight: 44)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    } else {
                        HStack(spacing: 10) {
                            PulsingDot(size: 8, color: HalColors.textFaint).frame(width: 8, height: 8)
                            Text(Strings.modelsLoading).font(.callout).foregroundStyle(HalColors.textMuted)
                        }
                        .padding(.vertical, 12)
                    }
                }
            }
            .scrollIndicators(.visible)
            if showEffort {
                HalDivider().padding(.vertical, 4)
                Text(Strings.effortTitle)
                    .font(.headline)
                    .foregroundStyle(HalColors.text)
                    .accessibilityAddTraits(.isHeader)
                if effortLevels.isEmpty {
                    Text(Strings.noEffort(modelName.flatMap { $0.isBlank ? nil : $0 } ?? Strings.modelDefault))
                        .font(.callout)
                        .foregroundStyle(HalColors.textMuted)
                } else {
                    FlowLayout(spacing: 8) {
                        ForEach(effortLevels, id: \.self) { level in
                            EffortChip(label: effortLabel(level), selected: level == effort) {
                                Haptics.click()
                                if level != effort { onEffort(level) }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Move VoiceOver to a view once the sheet's change has settled (focus set
/// in the same pass as the change is lost).
@MainActor
func focusSoon(_ focus: AccessibilityFocusState<Bool>.Binding) {
    Task {
        try? await Task.sleep(for: .milliseconds(300))
        focus.wrappedValue = true
    }
}

/// "Hand over to Codex?": the Mac's refusal if it gave one, then Hand over
/// and Cancel.
private struct HandoverView: View {
    let question: HandoverQuestion
    let error: String?
    /// Its height with room to spare, for the sheet to take.
    let onHeight: (CGFloat) -> Void
    @AccessibilityFocusState private var headingFocused: Bool

    var body: some View {
        // At the largest text sizes it may not fit even a full-height sheet:
        // then the heading and refusal scroll, and the buttons stay in reach.
        ViewThatFits(in: .vertical) {
            VStack(alignment: .leading, spacing: 12) {
                message(focus: true)
                buttons
            }
            VStack(alignment: .leading, spacing: 8) {
                ScrollView {
                    message(focus: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.bottom, 12)
                }
                .scrollBounceBehavior(.basedOnSize)
                .scrollIndicators(.visible)
                HalDivider()
                buttons
            }
        }
        .background(alignment: .top) {
            // Measured at its own height, whatever the sheet's is now.
            VStack(alignment: .leading, spacing: 12) {
                message(focus: false)
                buttons
            }
            .fixedSize(horizontal: false, vertical: true)
            .hidden()
            .accessibilityHidden(true)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { onHeight($0) }
        }
        .onAppear { focusSoon($headingFocused) }
        .onChange(of: error) { _, error in
            if let error { AccessibilityNotification.Announcement(error).post() }
        }
    }

    /// The heading; `focus` for the one VoiceOver goes to, not the measuring copy.
    @ViewBuilder private func heading(focus: Bool) -> some View {
        let to = question.to.account?.name ?? ""
        let title =
            !question.move
            ? Strings.handoverTitle(question.to.provider)
            : question.running ? Strings.moveTitleRunning(to) : Strings.moveTitle(to)
        let heading = SheetHeading(text: title).padding(.top, 20)
        if focus { heading.accessibilityFocused($headingFocused) } else { heading }
    }

    private func message(focus: Bool) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            heading(focus: focus)
            if let error {
                Text(error)
                    .font(.callout)
                    .foregroundStyle(HalColors.danger)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("handover.error")
            }
        }
    }

    private var buttons: some View {
        VStack(spacing: 4) {
            Button {
                // The success haptic waits for the Mac's yes (`ThreadModel.confirmHandover`).
                Haptics.click()
                question.onConfirm()
            } label: {
                HStack(spacing: 10) {
                    if question.busy {
                        PulsingDot(size: 8, color: HalColors.textFaint)
                            .frame(width: 8, height: 8)
                            .accessibilityHidden(true)
                    }
                    Text(
                        question.move
                            ? Strings.moveConfirm(question.to.account?.name ?? "")
                            : Strings.handoverConfirm(question.to.displayName)
                    )
                    .multilineTextAlignment(.center)
                }
            }
            .buttonStyle(.halPrimary)
            .disabled(question.busy)
            .accessibilityValue(question.busy ? (question.move ? Strings.moving : Strings.handingOver) : "")
            .accessibilityIdentifier("handover.confirm")
            // Quiet, as Android's text button: the choice that changes nothing.
            Button {
                Haptics.click()
                question.onCancel()
            } label: {
                Text(Strings.cancel)
                    .font(.body.weight(.medium))
                    .foregroundStyle(question.busy ? HalColors.textFaint : HalColors.textMuted)
                    .frame(maxWidth: .infinity, minHeight: 48)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(question.busy)
            .accessibilityIdentifier("handover.cancel")
        }
        .padding(.top, 8)
    }
}

private struct EffortChip: View {
    let label: String
    let selected: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Text(label)
                .font(.subheadline.weight(.medium))
                .foregroundStyle(selected ? HalColors.text : HalColors.textMuted)
                .padding(.horizontal, 14)
                .frame(minHeight: 44)
                .background(selected ? HalColors.accentSoft : .clear, in: RoundedRectangle(cornerRadius: HalRadii.control))
                .overlay(
                    RoundedRectangle(cornerRadius: HalRadii.control)
                        .stroke(selected ? HalColors.accent : HalColors.border))
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier("effort.option")
    }
}

/// The `/context` breakdown: a stacked bar, then a row per category, as on
/// the desktop.
struct ContextSheet: View {
    let context: ContextInfo

    var body: some View {
        let window = context.maxTokens
        let used = context.used.enumerated().map { ix, slice in (slice, categoryColor(slice.id, ix)) }
        let share = { (tokens: Int64) in CGFloat(min(max(Double(tokens) / Double(max(window, 1)), 0), 1)) }
        // Full but not broken down (an agent that only says the total): the total alone.
        let raw: [(CGFloat, Color)] = {
            let sliced = used.map { (share($0.0.tokens), $0.1) }
            if !sliced.isEmpty { return sliced.filter { $0.0 > 0 } }
            let total = CGFloat(min(max(context.fraction, 0), 1))
            return context.totalTokens > 0 ? [(total, HalColors.accent)] : []
        }()
        let rawBuffer = share(context.bufferTokens)
        // Over the window altogether (a full one, a big buffer): shrunk to fit the bar.
        let sum = raw.reduce(0) { $0 + $1.0 } + rawBuffer
        let fit = sum > 1 ? 1 / sum : 1
        let parts = raw.map { ($0.0 * fit, $0.1) }
        let buffer = rawBuffer * fit
        let percent = shareLabel(context.totalTokens, max: window)
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .lastTextBaseline) {
                    SheetHeading(text: Strings.contextTitle)
                    Spacer()
                    Text(Strings.contextUsed(formatTokens(context.totalTokens), formatTokens(window)))
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(HalColors.textMuted)
                }
                .padding(.top, 20)
                GeometryReader { geometry in
                    HStack(spacing: 0) {
                        ForEach(Array(parts.enumerated()), id: \.offset) { _, part in
                            part.1.frame(width: geometry.size.width * part.0)
                        }
                        Spacer(minLength: 0)
                        if buffer > 0 { HalColors.borderStrong.frame(width: geometry.size.width * buffer) }
                    }
                }
                .frame(height: 10)
                .background(HalColors.surfaceHover)
                .clipShape(Capsule())
                Text(
                    context.autoCompactAt.map { Strings.contextCompactsAt(percent, formatTokens($0)) }
                        ?? Strings.contextCompactOff(percent)
                )
                .font(.footnote)
                .foregroundStyle(HalColors.textFaint)
                HalDivider()
                VStack(spacing: 0) {
                    ForEach(Array(used.enumerated()), id: \.offset) { _, entry in
                        ContextRow(swatch: entry.1, name: entry.0.name, tokens: entry.0.tokens, max: window)
                        if entry.0.id == "messages" {
                            ForEach(Array(context.messageParts.enumerated()), id: \.offset) { _, part in
                                ContextRow(swatch: nil, name: part.name, tokens: part.tokens, max: window, nested: true)
                            }
                        }
                    }
                    if context.bufferTokens > 0 {
                        ContextRow(
                            swatch: HalColors.borderStrong, name: Strings.contextBuffer, tokens: context.bufferTokens,
                            max: window)
                    }
                    if let free = context.freeTokens {
                        ContextRow(
                            swatch: HalColors.surfaceHover, name: Strings.contextFree, tokens: free, max: window,
                            outlined: true)
                    }
                }
            }
            .padding(.horizontal, 16)
            .padding(.bottom, 20)
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .presentationBackground(HalColors.menuBg)
        .accessibilityIdentifier("sheet.context")
    }
}

private struct ContextRow: View {
    let swatch: Color?
    let name: String
    let tokens: Int64
    let max: Int64
    var nested = false
    var outlined = false

    var body: some View {
        HStack(spacing: 10) {
            if let swatch {
                RoundedRectangle(cornerRadius: HalRadii.badge)
                    .fill(swatch)
                    .frame(width: 12, height: 12)
                    .overlay {
                        if outlined { RoundedRectangle(cornerRadius: HalRadii.badge).stroke(HalColors.borderStrong) }
                    }
            }
            Text(name)
                .font(nested ? .footnote : .callout)
                .foregroundStyle(nested ? HalColors.textFaint : HalColors.textMuted)
                .lineLimit(1)
            Spacer(minLength: 0)
            Text(formatTokens(tokens))
                .font(.callout)
                .foregroundStyle(nested ? HalColors.textMuted : HalColors.text)
            Text(shareLabel(tokens, max: max))
                .font(.footnote)
                .foregroundStyle(HalColors.textFaint)
                .frame(width: 44, alignment: .trailing)
        }
        .frame(minHeight: nested ? 32 : 40)
        .padding(.leading, nested ? 22 : 0)
        .accessibilityElement(children: .combine)
    }
}

/// Pick how much a new thread may do unasked, as the desktop's permission menu.
struct PermissionModeSheet: View {
    let mode: PermissionMode
    /// The modes the chosen model's provider offers.
    var modes: [PermissionMode] = allPermissionModes
    let onMode: (PermissionMode) -> Void

    var body: some View {
        // Scrolls where it doesn't fit (a small phone, large text).
        ScrollView {
            VStack(alignment: .leading, spacing: 8) {
                SheetHeading(text: Strings.permissionsTitle).padding(.top, 20)
                ForEach(modes, id: \.self) { m in
                    SheetOptionRow(
                        title: Strings.modeName(m), description: Strings.modeDescription(m), selected: m == mode,
                        titleColor: m == .fullAccess ? HalColors.warning : HalColors.text
                    ) { onMode(m) }
                }
            }
            .padding(.horizontal, 16)
            .padding(.bottom, 16)
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .presentationBackground(HalColors.menuBg)
        .accessibilityIdentifier("sheet.mode")
    }
}
