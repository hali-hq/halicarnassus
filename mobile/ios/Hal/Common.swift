import SwiftUI

// Small pieces several screens share (Android's `Common.kt`).

/// One line saying where the connection stands, for a subtitle.
func connectionLine(_ state: ConnectionState) -> String {
    switch state {
    case .connected: Strings.statusConnected
    case .connecting: Strings.statusConnecting
    case .pairing: Strings.statusPairing
    case .waiting: Strings.statusWaiting
    case .paused: Strings.statusPaused
    case .refused: Strings.statusRefused
    case .unreachable: Strings.statusUnreachable
    case .notPaired: Strings.statusNotPaired
    }
}

/// A connection's state as a color: green connected, amber trying, red
/// refused, grey offline.
func connectionColor(_ state: ConnectionState) -> Color {
    switch state {
    case .connected: HalColors.success
    case .connecting, .waiting, .pairing: HalColors.warning
    case .refused: HalColors.danger
    default: HalColors.textFaint
    }
}

extension ConnectionState {
    var isConnected: Bool {
        if case .connected = self { true } else { false }
    }
}

/// A hairline horizontal divider in the theme's border color, shared across
/// lists, cards and sheets.
struct HalDivider: View {
    var color: Color = HalColors.border
    @Environment(\.displayScale) private var displayScale

    var body: some View {
        Rectangle()
            .fill(color)
            .frame(height: 1 / displayScale)
    }
}

/// What's wrong with the connection, and what to do about it, under a top
/// bar. Nothing while connected. Callers lay it over the top of their content
/// (`.overlay(alignment: .top)`), so it takes no room: coming and going it
/// never moves a row under a finger about to tap (#592). `below` is drawn in
/// the banner under its words, while it shows (what waits to send).
struct ConnectionBanner<Below: View>: View {
    let machine: Machine
    @ViewBuilder let below: Below
    @State private var confirmUnpair = false
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let state = machine.connection
        let hostName = machine.displayName
        VStack(spacing: 0) {
            if let note = machine.problem {
                Text(note)
                    .font(.footnote)
                    .foregroundStyle(HalColors.textMuted)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 16)
                    .padding(.vertical, 8)
                    .background(HalColors.surfaceOpaque, ignoresSafeAreaEdges: [])
                HalDivider()
            }
            if case .connecting(0) = state {
                ProgressView()
                    .progressViewStyle(.linear)
                    .tint(HalColors.accent)
                    .frame(height: 2)
            }
            if let problem = connectionProblem(state) {
                let severe: Bool =
                    switch state {
                    case .refused: true
                    case .waiting(_, _, _, let unknownDevice): unknownDevice
                    default: false
                    }
                let tone = severe ? HalColors.danger : HalColors.warning
                VStack(spacing: 0) {
                    Rectangle().fill(tone.opacity(0.35)).frame(height: 1)
                    // At accessibility sizes the button goes under the words:
                    // beside them, neither would have room.
                    let words =
                        typeSize.isAccessibilitySize
                        ? AnyLayout(VStackLayout(alignment: .leading, spacing: 0))
                        : AnyLayout(HStackLayout(spacing: 12))
                    HStack(spacing: 12) {
                        Image(systemName: "icloud.slash")
                            .foregroundStyle(tone)
                        words {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(Strings.cantReach(hostName))
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(HalColors.text)
                                Text(problem)
                                    .font(.footnote)
                                    .foregroundStyle(HalColors.textMuted)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                            // Only on the user's word: a refusal is unauthenticated.
                            if severe {
                                Button {
                                    Haptics.click()
                                    confirmUnpair = true
                                } label: {
                                    Text(Strings.pairAgain)
                                        .font(.subheadline.weight(.medium))
                                        .foregroundStyle(tone)
                                        // One line, never broken mid-word.
                                        .fixedSize()
                                        .padding(.horizontal, 4)
                                        .frame(minHeight: 44)
                                        .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                            } else {
                                Button {
                                    Haptics.click()
                                    machine.retry()
                                } label: {
                                    Text(Strings.tryAgain)
                                        .font(.subheadline.weight(.medium))
                                        .foregroundStyle(tone)
                                        // One line, never broken mid-word.
                                        .fixedSize()
                                        .padding(.horizontal, 4)
                                        .frame(minHeight: 44)
                                        .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                                .accessibilityIdentifier("banner.retry")
                            }
                        }
                    }
                    .padding(.leading, 16)
                    .padding(.trailing, 12)
                    .padding(.vertical, 6)
                    below
                    Rectangle().fill(tone.opacity(0.35)).frame(height: 1)
                }
                // Not under the top bar: a strip below it, as on Android.
                .background(severe ? HalColors.dangerCardBg : HalColors.warningCardBg, ignoresSafeAreaEdges: [])
                .accessibilityElement(children: .contain)
                .accessibilityIdentifier("banner")
                // Over the content now, so first for VoiceOver, as it was on top before.
                .accessibilitySortPriority(1)
            }
        }
        .animation(.default, value: connectionProblem(state))
        .confirmationDialog(
            Strings.unpairTitle, isPresented: $confirmUnpair, titleVisibility: .visible
        ) {
            Button(Strings.unpair, role: .destructive) { machine.unpair() }
        } message: {
            Text(Strings.unpairBody(hostName))
        }
    }
}

extension ConnectionBanner where Below == EmptyView {
    init(machine: Machine) {
        self.init(machine: machine) { EmptyView() }
    }
}

/// What the connection banner says is wrong with `state`: nil while it
/// doesn't show.
func connectionProblem(_ state: ConnectionState) -> String? {
    switch state {
    case .waiting(_, _, let error, _): error
    case .connecting(let attempt): attempt > 0 ? Strings.statusConnecting : nil
    case .refused(let message): message
    case .unreachable(let reason): reason
    default: nil
    }
}

/// Up to two uppercase initials for a name, as the desktop's
/// `project_initials` makes them.
func projectInitials(_ name: String) -> String {
    var words: [String] = []
    var prev: Character?
    for c in name {
        if c.isLetter || c.isNumber {
            let newWord =
                prev.map { !($0.isLetter || $0.isNumber) || ($0.isLowercase && c.isUppercase) } ?? true
            if newWord || words.isEmpty { words.append(String(c)) } else { words[words.count - 1].append(c) }
        }
        prev = c
    }
    let letters: String =
        switch words.count {
        case 0: "?"
        case 1: String(words[0].prefix(2))
        default: String(words[0].prefix(1)) + String(words[1].prefix(1))
        }
    return letters.uppercased()
}

/// A name's series color (0 to 6), as the desktop's `project_color` picks
/// it (FNV-1a and Murmur3's finalizer).
func projectSeriesIndex(_ name: String) -> Int {
    var hash: UInt32 = 0x811c_9dc5
    for byte in name.utf8 { hash = (hash ^ UInt32(byte)) &* 0x0100_0193 }
    hash ^= hash >> 16
    hash = hash &* 0x85eb_ca6b
    hash ^= hash >> 13
    hash = hash &* 0xc2b2_ae35
    hash ^= hash >> 16
    return Int(hash % 7)
}

/// A name's tile: its initials on its series color.
struct InitialsTile: View {
    let name: String
    let size: CGFloat
    var bordered = false

    var body: some View {
        let color = HalColors.series[projectSeriesIndex(name)]
        let shape = RoundedRectangle(cornerRadius: HalRadii.icon(for: size), style: .continuous)
        Text(projectInitials(name))
            .font(.system(size: size * 0.40, weight: .bold))
            .foregroundStyle(color)
            .lineLimit(1)
            .frame(width: size, height: size)
            .background(color.opacity(bordered ? 0.22 : 0.20), in: shape)
            .overlay { if bordered { shape.strokeBorder(color.opacity(0.45), lineWidth: 1) } }
            .accessibilityHidden(true)
    }
}

/// A project's icon from the Mac (via `HalImage`), or its deterministic
/// two-letter series tile while loading or when it has no icon.
struct ProjectAvatar: View {
    let project: ProjectInfo
    var size: CGFloat = 40

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: HalRadii.icon(for: size), style: .continuous)
        if project.projectless {
            NoProjectIcon(size: size)
        } else if let icon = project.icon, !icon.isEmpty {
            HalImage(ref: icon, maxPixels: pixels(forPoints: size)) { image in
                Image(uiImage: image)
                    .resizable()
                    .scaledToFill()
                    .frame(width: size, height: size)
                    .clipShape(shape)
                    .accessibilityHidden(true)
            } placeholder: { _ in
                InitialsTile(name: project.name, size: size)
            }
        } else {
            InitialsTile(name: project.name, size: size)
        }
    }
}

/// The "No project" group's icon, as the Mac's sidebar draws it: a folder's
/// outline in dashes (a folder that isn't there), on a faint tile where a
/// project's avatar goes.
struct NoProjectIcon: View {
    var size: CGFloat = 40

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: HalRadii.icon(for: size), style: .continuous)
        let side = size * 0.6
        // The Mac's 16-unit outline, scaled to the box.
        let u = side / 16
        Path { p in
            p.move(to: CGPoint(x: 1.5 * u, y: 13.5 * u))
            p.addLine(to: CGPoint(x: 1.5 * u, y: 2.5 * u))
            p.addLine(to: CGPoint(x: 6 * u, y: 2.5 * u))
            p.addLine(to: CGPoint(x: 7.5 * u, y: 4 * u))
            p.addLine(to: CGPoint(x: 14.5 * u, y: 4 * u))
            p.addLine(to: CGPoint(x: 14.5 * u, y: 13.5 * u))
            p.closeSubpath()
        }
        .stroke(HalColors.textMuted, style: StrokeStyle(lineWidth: 1.2 * u, dash: [2 * u, 1.5 * u]))
        .frame(width: side, height: side)
        .frame(width: size, height: size)
        .background(HalColors.textMuted.opacity(0.10), in: shape)
        .accessibilityHidden(true)
    }
}

/// The "No project" group's key (the core's `projectlessKey()`): its
/// `ProjectInfo.path` and its threads' `project`. Not a folder.
let projectlessGroupKey = projectlessKey()

/// Whether `path` is the "No project" group's key rather than a folder.
func isProjectlessKey(_ path: String?) -> Bool { path == projectlessGroupKey }

/// A Mac's tile, with its connection's dot at the corner.
struct MacBadge: View {
    let name: String
    let connection: ConnectionState
    let size: CGFloat
    /// What's behind the badge, to cut the dot out of.
    let background: Color

    var body: some View {
        InitialsTile(name: name, size: size, bordered: true)
            .overlay(alignment: .bottomTrailing) {
                Circle()
                    .fill(connectionColor(connection))
                    .padding(2)
                    .background(background, in: Circle())
                    .frame(width: 11, height: 11)
                    .offset(x: 2, y: 2)
            }
    }
}

/// A count on a colored pill.
struct AttentionCountPill: View {
    let count: Int
    let color: Color

    var body: some View {
        Text("\(count)")
            .font(.system(size: 10, weight: .bold))
            .foregroundStyle(HalColors.appBg)
            .padding(.horizontal, 5)
            .frame(minHeight: 16)
            .background(color, in: Capsule())
    }
}

/// The desktop's `circle-dashed`: a turn under way. Drawn once, not animated.
struct DottedCircle: View {
    let color: Color
    let size: CGFloat

    var body: some View {
        Canvas { context, canvas in
            let stroke = max(canvas.width * 0.14, 1.3)
            let rect = CGRect(origin: .zero, size: canvas).insetBy(dx: stroke / 2, dy: stroke / 2)
            let step = 360.0 / 8
            let sweep = step * 0.30
            for i in 0..<8 {
                var path = Path()
                let start = -90 - sweep / 2 + Double(i) * step
                path.addArc(
                    center: CGPoint(x: rect.midX, y: rect.midY), radius: rect.width / 2,
                    startAngle: .degrees(start), endAngle: .degrees(start + sweep), clockwise: false)
                context.stroke(path, with: .color(color), style: StrokeStyle(lineWidth: stroke, lineCap: .round))
            }
        }
        .frame(width: size, height: size)
    }
}

/// The mark for an idle thread whose subthreads are working, as the
/// desktop's `circle-dashed-dot`: `DottedCircle`'s ring, faded, around a
/// solid dot. Static, so it costs nothing while it shows.
struct NestedRing: View {
    let color: Color
    let size: CGFloat

    var body: some View {
        // The desktop's dot: r = 3.3 inside the ring's r = 9.
        let stroke = max(size * 0.14, 1.3)
        let dot = (size - stroke) * 3.3 / 9
        ZStack {
            DottedCircle(color: color.opacity(0.52), size: size)
            Circle().fill(color).frame(width: dot, height: dot)
        }
        .frame(width: size, height: size)
    }
}

/// A thread's turn state at a glance, as the desktop's sidebar: amber
/// question or shield waiting on the user, a dotted circle while working, a
/// green check when it finished unseen. An idle thread also shows its
/// subthreads' state: amber when one waits, a nested ring while some work.
struct ThreadStatusIcon: View {
    let thread: ThreadInfo
    var size: CGFloat = 16
    var subthreads: SubthreadRollup = .none

    var body: some View {
        let icon = size <= 16 ? 14.0 : 16.0
        Group {
            if thread.needsInput {
                Image(systemName: thread.pendingQuestion ? "questionmark.circle" : "checkmark.shield")
                    .font(.system(size: icon))
                    .foregroundStyle(HalColors.warning)
                    .accessibilityLabel(thread.pendingQuestion ? Strings.waitingAnswer : Strings.waitingPermission)
            } else if thread.running {
                DottedCircle(color: HalColors.info, size: icon)
                    .accessibilityElement()
                    .accessibilityLabel(Strings.working)
            } else if subthreads.hasActivity {
                HStack(spacing: 4) {
                    subthreadMark(icon)
                    if thread.unseen { unseenMark(icon) }
                }
            } else if thread.unseen {
                unseenMark(icon)
            }
        }
        .frame(minWidth: size, minHeight: size)
        .fixedSize()
    }

    @ViewBuilder private func subthreadMark(_ icon: CGFloat) -> some View {
        if subthreads.needsInput > 0 {
            Image(systemName: subthreads.pendingQuestion ? "questionmark.circle" : "checkmark.shield")
                .font(.system(size: icon))
                .foregroundStyle(HalColors.warning)
                .accessibilityLabel(
                    subthreads.pendingQuestion ? Strings.subthreadWaitingAnswer : Strings.subthreadWaitingPermission)
        } else {
            // The row's "N subthreads working" pill says it already.
            NestedRing(color: HalColors.info, size: icon).accessibilityHidden(true)
        }
    }

    private func unseenMark(_ icon: CGFloat) -> some View {
        Image(systemName: "checkmark.circle")
            .font(.system(size: icon))
            .foregroundStyle(HalColors.success)
            .accessibilityLabel(Strings.unseen)
    }
}

/// Quiet chips for an idle thread's background subagents and shell commands.
struct BackgroundStatusChips: View {
    let thread: ThreadInfo

    var body: some View {
        HStack(spacing: 5) {
            if thread.bgAgents > 0 {
                chip("cpu", Int(thread.bgAgents), HalColors.series[2], Strings.bgAgents(Int(thread.bgAgents)))
            }
            if thread.bgCommands > 0 {
                chip("terminal", Int(thread.bgCommands), HalColors.textMuted, Strings.bgCommands(Int(thread.bgCommands)))
            }
        }
    }

    private func chip(_ icon: String, _ count: Int, _ tint: Color, _ label: String) -> some View {
        HStack(spacing: 3) {
            Image(systemName: icon).font(.system(size: 9))
            Text("\(count)").font(.caption2)
        }
        .foregroundStyle(tint)
        .padding(.horizontal, 5)
        .padding(.vertical, 2)
        .background(tint.opacity(0.14), in: RoundedRectangle(cornerRadius: HalRadii.badge))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(label)
    }
}

/// How long ago `seconds` (Unix) was, as a list shows it: `now`, `12m`,
/// `2h`, `3d`; nil from a week on, for a date instead.
func shortAge(_ seconds: Int64, now: Int64) -> String? {
    let ago = max(0, now - seconds)
    switch ago {
    case ..<60: return Strings.ageNow
    case ..<3600: return "\(ago / 60)m"
    case ..<86_400: return "\(ago / 3600)h"
    case ..<(7 * 86_400): return "\(ago / 86_400)d"
    default: return nil
    }
}

/// `shortAge`, or the day and month ("20 Nov") from a week on.
func shortRelativeTime(_ seconds: Int64, now: Date = .now) -> String {
    shortAge(seconds, now: Int64(now.timeIntervalSince1970))
        ?? Date(timeIntervalSince1970: TimeInterval(seconds)).formatted(.dateTime.day().month(.abbreviated))
}

/// Transcript timestamp matching desktop `plugins/conversation/src/time.rs`:
/// "14:32" today, "Yesterday 14:32", "Mon 14:32" this past week, "Nov 21,
/// 14:32" this year, else "Nov 21, 2025, 14:32" (using the user's locale
/// 12/24-hour clock).
func transcriptTime(
    _ seconds: Int64,
    now: Date = .now,
    calendar: Calendar = .current,
    locale: Locale = .current
) -> String {
    let date = Date(timeIntervalSince1970: TimeInterval(seconds))
    var timeStyle = Date.FormatStyle(time: .shortened)
    timeStyle.calendar = calendar
    timeStyle.timeZone = calendar.timeZone
    timeStyle.locale = locale
    let clock = date.formatted(timeStyle)
    // Use era-relative day ordinality rather than startOfDay subtraction:
    // on midnight-less DST spring-forward days (e.g. America/Havana),
    // startOfDay is 01:00 so the span to the next day's 00:00 is 23h (0 days).
    let days: Int? =
        if calendar.component(.era, from: date) == calendar.component(.era, from: now),
            let thenDay = calendar.ordinality(of: .day, in: .era, for: date),
            let nowDay = calendar.ordinality(of: .day, in: .era, for: now)
        {
            nowDay - thenDay
        } else {
            nil
        }
    switch days {
    case .some(0):
        return clock
    case .some(1):
        return Strings.yesterdayTime(clock)
    case .some(2...6):
        var style = Date.FormatStyle().weekday(.abbreviated)
        style.calendar = calendar
        style.timeZone = calendar.timeZone
        style.locale = locale
        return "\(date.formatted(style)) \(clock)"
    default:
        let sameYear =
            calendar.component(.era, from: date) == calendar.component(.era, from: now)
            && calendar.component(.year, from: date) == calendar.component(.year, from: now)
        var style = Date.FormatStyle().month(.abbreviated).day()
        if !sameYear { style = style.year() }
        style.calendar = calendar
        style.timeZone = calendar.timeZone
        style.locale = locale
        return "\(date.formatted(style)), \(clock)"
    }
}

/// A centered message for an empty screen.
struct EmptyState: View {
    let title: String
    var message: String?
    /// A Retry under it, when there's something to try again.
    var onRetry: (() -> Void)?

    var body: some View {
        VStack(spacing: 8) {
            Text(title)
                .font(.headline)
                .foregroundStyle(HalColors.textMuted)
            if let message {
                Text(message)
                    .font(.subheadline)
                    .foregroundStyle(HalColors.textFaint)
                    .multilineTextAlignment(.center)
            }
            if let onRetry {
                Button(Strings.retry) {
                    Haptics.click()
                    onRetry()
                }
                .buttonStyle(HalSecondaryButtonStyle(tint: HalColors.accent))
                .frame(maxWidth: 200)
                .padding(.top, 8)
                .accessibilityIdentifier("emptyState.retry")
            }
        }
        .padding(32)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
