import SwiftUI

/// The drawer over the project hub (Android's `MachinesDrawer`): the chosen
/// Mac at the top, a tap away from the others and pairing another; then its
/// threads waiting on the user (when any) and its projects. Settings at the
/// top right.
struct MachinesDrawer: View {
    let hub: Hub
    let currentProject: OpenProject?
    /// The app-wide panel open full screen, if any.
    let currentPanel: OpenAppPanel?
    let onOpenProject: (OpenProject) -> Void
    let onOpenPanel: (OpenAppPanel) -> Void
    /// A thread waiting on the user, opened over its project's hub.
    let onOpenThread: (_ hostId: String, _ threadId: String, _ project: String) -> Void
    let onAddMac: () -> Void
    let onOpenSettings: () -> Void

    @State private var expanded = false

    var body: some View {
        let machine = hub.active.flatMap(hub.machine)
        VStack(spacing: 0) {
            MacSwitcherHeader(
                machines: hub.machines, active: machine, expanded: $expanded,
                onSelectMac: { hub.select($0) }, onAddMac: onAddMac, onOpenSettings: onOpenSettings)
            HalDivider()
            if let machine {
                MachineProjectsBody(
                    machine: machine,
                    currentProject: currentProject?.hostId == machine.hostId ? currentProject?.path : nil,
                    currentPanel: currentPanel?.hostId == machine.hostId && currentPanel?.link == nil
                        ? currentPanel?.show : nil,
                    onOpenProject: { onOpenProject(OpenProject(hostId: machine.hostId, path: $0)) },
                    onOpenPanel: { onOpenPanel(OpenAppPanel(hostId: machine.hostId, show: $0.show, title: $0.title)) },
                    onOpenThread: { onOpenThread(machine.hostId, $0, $1) }
                )
                .environment(\.halMachine, machine)
                .id(machine.instanceId)
            }
            Spacer(minLength: 0)
        }
        .background(HalCanvas())
    }
}

private struct MacSwitcherHeader: View {
    let machines: [Machine]
    let active: Machine?
    @Binding var expanded: Bool
    let onSelectMac: (String) -> Void
    let onAddMac: () -> Void
    let onOpenSettings: () -> Void

    var body: some View {
        let name = active?.displayName ?? ""
        let connection = active?.connection ?? .notPaired
        // Something waiting on another Mac: a dot, so it isn't missed.
        let others = machines.filter { $0 !== active }.flatMap { $0.threads.values }
        let otherNeedsInput = others.contains { $0.needsInput }
        let otherUnseen = others.contains { $0.unseen }
        let status =
            machines.count > 1
            ? "\(connectionLine(connection)) · \(Strings.macCount(machines.count))" : connectionLine(connection)
        VStack(spacing: 0) {
            HStack(spacing: 4) {
                Button {
                    Haptics.click()
                    withAnimation(.snappy) { expanded.toggle() }
                } label: {
                    HStack(spacing: 10) {
                        MacBadge(name: name, connection: connection, size: 32, background: HalColors.barBg)
                        VStack(alignment: .leading, spacing: 1) {
                            HStack(spacing: 5) {
                                Text(name)
                                    .font(.headline)
                                    .foregroundStyle(HalColors.text)
                                    .lineLimit(1)
                                if !expanded && (otherNeedsInput || otherUnseen) {
                                    Circle()
                                        .fill(otherNeedsInput ? HalColors.warning : HalColors.success)
                                        .frame(width: 7, height: 7)
                                }
                                Image(systemName: "chevron.down")
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(HalColors.textMuted)
                                    .rotationEffect(.degrees(expanded ? 180 : 0))
                            }
                            Text(status)
                            .font(.caption2)
                            .foregroundStyle(connection.isConnected ? HalColors.textFaint : HalColors.warning)
                            .lineLimit(1)
                        }
                        Spacer(minLength: 0)
                    }
                    .padding(.horizontal, 6)
                    .padding(.vertical, 4)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(Strings.switchMac(name))
                .accessibilityValue(status)
                .accessibilityAddTraits(.isButton)
                .accessibilityIdentifier("drawer.switcher")
                Button(action: onOpenSettings) {
                    Image(systemName: "gearshape")
                        .font(.system(size: 19))
                        .foregroundStyle(HalColors.textMuted)
                        .frame(width: 44, height: 44)
                }
                .accessibilityLabel(Strings.settings)
                .accessibilityIdentifier("drawer.settings")
            }
            .padding(.leading, 10)
            .padding(.trailing, 6)
            .padding(.vertical, 8)
            if expanded {
                HalDivider()
                VStack(spacing: 2) {
                    ForEach(machines) { machine in
                        DropdownMacRow(machine: machine, selected: machine === active) {
                            Haptics.click()
                            withAnimation(.snappy) { expanded = false }
                            onSelectMac(machine.hostId)
                        }
                    }
                    HalDivider().padding(.horizontal, 6).padding(.vertical, 4)
                    Button {
                        Haptics.click()
                        expanded = false
                        onAddMac()
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: "plus")
                                .font(.system(size: 14, weight: .semibold))
                                .foregroundStyle(HalColors.success)
                                .frame(width: 26, height: 26)
                                .background(HalColors.surfaceHover, in: RoundedRectangle(cornerRadius: HalRadii.item))
                            Text(Strings.addMac)
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(HalColors.textMuted)
                            Spacer()
                        }
                        .padding(.horizontal, 10)
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("drawer.addMac")
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 6)
                .background(HalColors.sidebarBg)
                .transition(.opacity.combined(with: .move(edge: .top)))
            }
        }
    }
}

private struct DropdownMacRow: View {
    let machine: Machine
    let selected: Bool
    let onSelect: () -> Void

    var body: some View {
        let name = machine.displayName
        let threads = machine.threads.values
        let needsInput = threads.count { $0.needsInput }
        let unseen = threads.count { $0.unseen }
        let news = needsInput > 0 ? Strings.macNeedsInput(name) : unseen > 0 ? Strings.macUnseen(name) : nil
        Button(action: onSelect) {
            HStack(spacing: 10) {
                MacBadge(
                    name: name, connection: machine.connection, size: 28,
                    background: selected ? HalColors.selectionOverSidebar : HalColors.sidebarBg)
                VStack(alignment: .leading, spacing: 1) {
                    Text(name)
                        .font(.subheadline.weight(selected ? .semibold : .regular))
                        .foregroundStyle(HalColors.text)
                        .lineLimit(1)
                    Text(connectionLine(machine.connection))
                        .font(.caption2)
                        .foregroundStyle(machine.connection.isConnected ? HalColors.textFaint : HalColors.warning)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
                if needsInput > 0 || unseen > 0 {
                    AttentionCountPill(
                        count: needsInput > 0 ? needsInput : unseen,
                        color: needsInput > 0 ? HalColors.warning : HalColors.success)
                }
                if selected {
                    Image(systemName: "checkmark")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(HalColors.accent)
                }
            }
            .padding(.horizontal, 10)
            .frame(minHeight: 46)
            .background(selected ? HalColors.selection : .clear, in: RoundedRectangle(cornerRadius: HalRadii.control))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel([name, news].compactMap { $0 }.joined(separator: ". "))
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
        .accessibilityIdentifier("drawer.mac")
    }
}

/// The chosen Mac's connection, threads waiting on the user, and projects.
private struct MachineProjectsBody: View {
    let machine: Machine
    let currentProject: String?
    let currentPanel: String?
    let onOpenProject: (String) -> Void
    let onOpenPanel: (PanelInfo) -> Void
    let onOpenThread: (_ threadId: String, _ project: String) -> Void
    /// The held rows' height in the banner: the list starts that much lower,
    /// so they cover nothing. It changes as messages are held, sent or
    /// cancelled, not as the connection comes or goes.
    @State private var heldRoom: CGFloat = 0

    var body: some View {
        let projects = machine.projects
        let threads = machine.threads
        let connected = machine.connection.isConnected
        let appPanels = machine.appPanels()
        // While the banner shows, it lists what waits to send under its own
        // words: drawn over the top of the list, it would cover a section there.
        let bannerShows = connectionProblem(machine.connection) != nil
        let held = bannerShows && !machine.pending.isEmpty
        VStack(spacing: 0) {
            if projects.isEmpty && appPanels.isEmpty && machine.pending.isEmpty {
                if connected {
                    EmptyState(title: Strings.projectsEmpty)
                } else {
                    PulsingDot(size: 10, color: HalColors.textFaint, label: Strings.loading)
                        .frame(width: 10, height: 10)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            } else {
                let waiting = needsInputThreads(projects, threads)
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        if held {
                            Color.clear.frame(height: heldRoom)
                        } else {
                            pendingSection(threads: threads)
                        }
                        // Gone entirely (no heading or divider) once nothing waits.
                        if !waiting.isEmpty {
                            DrawerHeading(
                                text: "\(Strings.drawerNeedsInput.uppercased()) · \(waiting.count)",
                                color: HalColors.warning)
                            ForEach(waiting, id: \.0.id) { thread, project in
                                NeedsInputRow(thread: thread, project: project) {
                                    Haptics.click()
                                    onOpenThread(thread.id, project.path)
                                }
                            }
                            HalDivider().padding(.horizontal, 12).padding(.vertical, 6)
                        }
                        panelsSection(appPanels)
                        if projects.isEmpty {
                            if connected {
                                EmptyState(title: Strings.projectsEmpty)
                            } else {
                                PulsingDot(size: 10, color: HalColors.textFaint, label: Strings.loading)
                                    .frame(width: 10, height: 10)
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 32)
                            }
                        } else {
                            DrawerHeading(text: Strings.drawerProjects.uppercased())
                            ForEach(projects, id: \.path) { project in
                                DrawerProjectRow(
                                    project: project, rows: threadRows(project, threads),
                                    selected: project.path == currentProject
                                ) {
                                    Haptics.click()
                                    onOpenProject(project.path)
                                }
                            }
                        }
                    }
                    .padding(.bottom, 12)
                }
            }
        }
        // Over the top, taking no room: it never moves what's under a finger (#592).
        .overlay(alignment: .top) {
            ConnectionBanner(machine: machine) {
                if !machine.pending.isEmpty {
                    VStack(alignment: .leading, spacing: 4) { pendingRows(threads: threads) }
                        .padding(.leading, 16)
                        .padding(.trailing, 12)
                        .padding(.bottom, 8)
                        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { heldRoom = $0 }
                }
            }
        }
    }
}

extension MachineProjectsBody {
    /// Held offline sends and in-flight sends inside the drawer's scroll view,
    /// showing Cancel only when the core reports the op as held and unsent.
    @ViewBuilder fileprivate func pendingSection(threads: [String: ThreadInfo]) -> some View {
        if !machine.pending.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                Text(Strings.pendingHeading)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(HalColors.accent)
                pendingRows(threads: threads)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            HalDivider()
        }
    }

    /// One row per held or in-flight send, each with its Cancel while held.
    @ViewBuilder fileprivate func pendingRows(threads: [String: ThreadInfo]) -> some View {
        ForEach(machine.pending) { item in
            let said = item.text.isEmpty ? "📷" : item.text
            let text: String =
                if let threadId = item.thread {
                    Strings.pendingInThread(threads[threadId]?.title ?? Strings.untitledThread, said)
                } else {
                    Strings.pendingNewThread(said)
                }
            let cancellable = machine.canCancel(item)
            DrawerPendingRow(
                text: text, sent: !cancellable,
                onCancel: cancellable
                    ? {
                        Haptics.click()
                        machine.cancel(item)
                    } : nil)
        }
    }

    /// The Mac's app-wide panels (T-2o14), above its projects; nothing at
    /// all while it has none.
    @ViewBuilder fileprivate func panelsSection(_ panels: [PanelInfo]) -> some View {
        if !panels.isEmpty {
            VStack(alignment: .leading, spacing: 2) {
                DrawerHeading(text: Strings.drawerPanels.uppercased())
                ForEach(panels, id: \.show) { panel in
                    DrawerPanelRow(machine: machine, panel: panel, selected: panel.show == currentPanel) {
                        Haptics.click()
                        onOpenPanel(panel)
                    }
                }
                HalDivider().padding(.horizontal, 12).padding(.vertical, 6)
            }
        }
    }
}

/// An offline send (cancellable while held) or in-flight send awaiting ack.
private struct DrawerPendingRow: View {
    let text: String
    let sent: Bool
    let onCancel: (() -> Void)?
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // At accessibility sizes Cancel goes under the words: beside them,
        // neither would have room.
        let words =
            typeSize.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 0))
            : AnyLayout(HStackLayout(spacing: 8))
        HStack(spacing: 8) {
            Image(systemName: sent ? "arrow.up" : "clock")
                .font(.system(size: 14))
                .foregroundStyle(HalColors.textFaint)
            words {
                VStack(alignment: .leading, spacing: 1) {
                    Text(text)
                        .font(.subheadline)
                        .foregroundStyle(HalColors.text)
                        .lineLimit(1)
                    Text(sent ? Strings.pendingSending : Strings.pendingWaiting)
                        .font(.caption2)
                        .foregroundStyle(HalColors.textMuted)
                        .lineLimit(1)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                if let onCancel {
                    Button(action: onCancel) {
                        Text(Strings.cancel)
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(HalColors.accent)
                            // One line, never broken mid-word.
                            .fixedSize()
                            .padding(.horizontal, 6)
                            .frame(minHeight: 44)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("drawer.pendingCancel")
                }
            }
        }
        .frame(minHeight: 44)
    }
}

/// An app-wide panel in the drawer: its icon in a tile, its title.
private struct DrawerPanelRow: View {
    let machine: Machine
    let panel: PanelInfo
    let selected: Bool
    let onOpen: () -> Void

    var body: some View {
        Button(action: onOpen) {
            HStack(spacing: 12) {
                PanelIcon(machine: machine, panel: panel, tint: selected ? HalColors.accent : HalColors.textMuted)
                    .frame(width: 32, height: 32)
                    .background(
                        selected ? HalColors.accentSoft : HalColors.surfaceHover,
                        in: RoundedRectangle(cornerRadius: HalRadii.item))
                Text(panel.title)
                    .font(.subheadline.weight(selected ? .semibold : .medium))
                    .foregroundStyle(HalColors.text)
                    .lineLimit(1)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 10)
            .frame(minHeight: 44)
            .background(selected ? HalColors.selection : .clear, in: RoundedRectangle(cornerRadius: HalRadii.control))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.horizontal, 8)
        .padding(.vertical, 1)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
        .accessibilityIdentifier("drawer.panel")
    }
}

private struct DrawerHeading: View {
    let text: String
    var color = HalColors.textFaint

    var body: some View {
        Text(text)
            .font(.caption2.weight(.semibold))
            .foregroundStyle(color)
            .padding(.leading, 16)
            .padding(.top, 12)
            .padding(.bottom, 6)
            .accessibilityAddTraits(.isHeader)
    }
}

/// A thread waiting on the user, warm-tinted: its title, then its project and how long ago.
private struct NeedsInputRow: View {
    let thread: ThreadInfo
    let project: ProjectInfo
    let onOpen: () -> Void

    var body: some View {
        Button(action: onOpen) {
            HStack(spacing: 10) {
                ThreadStatusIcon(thread: thread)
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 5) {
                        Text(thread.title ?? Strings.untitledThread)
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(HalColors.text)
                            .lineLimit(1)
                        if thread.background {
                            Image(systemName: "bell.slash")
                                .font(.caption2)
                                .foregroundStyle(HalColors.textFaint)
                                .accessibilityLabel(Strings.backgroundThread)
                        }
                    }
                    Text("\(project.name) · \(shortRelativeTime(thread.updatedAt))")
                        .font(.caption2)
                        .foregroundStyle(HalColors.textMuted)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .frame(minHeight: 52)
            .background(HalColors.warningSoft, in: RoundedRectangle(cornerRadius: HalRadii.control))
            .overlay(RoundedRectangle(cornerRadius: HalRadii.control).strokeBorder(HalColors.warning.opacity(0.3)))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .accessibilityIdentifier("drawer.waiting")
    }
}

/// A project as one row: its tile, name, how many threads (and running),
/// and what needs a look.
private struct DrawerProjectRow: View {
    let project: ProjectInfo
    let rows: [ThreadRow]
    let selected: Bool
    let onOpen: () -> Void

    var body: some View {
        let needsInput = rows.count { $0.thread.needsInput }
        let unseen = rows.count { $0.thread.unseen }
        let running = rows.count { $0.thread.running }
        let subtitle =
            rows.isEmpty
            ? Strings.projectNoThreads
            : running > 0 ? Strings.threadsRunning(rows.count, running) : Strings.threads(rows.count)
        Button(action: onOpen) {
            HStack(spacing: 12) {
                ProjectAvatar(project: project, size: 32)
                VStack(alignment: .leading, spacing: 1) {
                    Text(project.name)
                        .font(.body.weight(.semibold))
                        .foregroundStyle(HalColors.text)
                        .lineLimit(1)
                    Text(subtitle)
                        .font(.caption)
                        .foregroundStyle(HalColors.textFaint)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
                HStack(spacing: 8) {
                    if running > 0 { DottedCircle(color: HalColors.info, size: 13) }
                    if needsInput > 0 {
                        AttentionCountPill(count: needsInput, color: HalColors.warning)
                    } else if unseen > 0 {
                        Image(systemName: "checkmark.circle")
                            .font(.system(size: 13))
                            .foregroundStyle(HalColors.success)
                    }
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .frame(minHeight: 54)
            .background(selected ? HalColors.selection : .clear, in: RoundedRectangle(cornerRadius: HalRadii.control))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.horizontal, 8)
        .padding(.vertical, 2)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
        .accessibilityIdentifier("drawer.project")
    }
}
