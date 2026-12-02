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
func isCurrentModel(_ thread: ThreadInfo, _ model: ModelInfo) -> Bool {
    model.value == (thread.modelId ?? thread.model)
}

/// The models by provider, in the Mac's order.
func byProvider(_ models: [ModelInfo]) -> [(provider: String, models: [ModelInfo])] {
    var out: [(provider: String, models: [ModelInfo])] = []
    for model in models {
        if let at = out.firstIndex(where: { $0.provider == model.provider }) {
            out[at].models.append(model)
        } else {
            out.append((model.provider, [model]))
        }
    }
    return out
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
    let action: () -> Void

    var body: some View {
        let full = modelChipLabel(name, effort: effort, fallback: Strings.modelDefault)
        let short = modelChipLabel(name, effort: nil, fallback: Strings.modelDefault)
        ToolbarChip(hint: Strings.modelHint(full), action: action) {
            ViewThatFits(in: .horizontal) {
                label(full)
                label(short)
            }
            Image(systemName: "chevron.down")
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(HalColors.textFaint)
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

    var body: some View {
        // No model yet (they're coming, or didn't): no effort to speak of.
        let showEffort = !(models == nil && modelName == nil && effortLevels.isEmpty)
        VStack(alignment: .leading, spacing: 8) {
            SheetHeading(text: Strings.modelTitle).padding(.top, 20)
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
                                Text(group.provider)
                                    .font(.subheadline.weight(.medium))
                                    .foregroundStyle(HalColors.textFaint)
                                    .padding(.leading, 4)
                                    .padding(.top, 8)
                                    .padding(.bottom, 4)
                            }
                            ForEach(group.models, id: \.value) { model in
                                let isSelected = selected(model)
                                SheetOptionRow(
                                    title: model.displayName, description: model.description, selected: isSelected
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
        .padding(.horizontal, 16)
        .padding(.bottom, 12)
        .background(HalColors.menuBg)
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .presentationBackground(HalColors.menuBg)
        .accessibilityIdentifier("sheet.model")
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
    let onMode: (PermissionMode) -> Void

    var body: some View {
        // Scrolls where it doesn't fit (a small phone, large text).
        ScrollView {
            VStack(alignment: .leading, spacing: 8) {
                SheetHeading(text: Strings.permissionsTitle).padding(.top, 20)
                ForEach(allPermissionModes, id: \.self) { m in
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
