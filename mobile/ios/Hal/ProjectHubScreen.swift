import SwiftUI

/// A project's home (Android's `ProjectHubScreen`): its threads (searchable,
/// sortable, subthreads folded under their parents) and its project-wide
/// plugin panels, switched with a floating tab bar at the bottom (hidden
/// when the project has none). It sits under the open conversation; the
/// menu button and the project's name open the drawer over it.
struct ProjectHubScreen: View {
    let machine: Machine
    let project: String
    let showMacName: Bool
    let tabPrefs: ProjectTabPrefs
    /// The conversation open on this Mac, lightly highlighted in the list.
    let activeThreadId: String?
    /// The tab the last project's hub was on: this one opens on it too, once
    /// it offers it.
    let carriedTab: String?
    /// The user picked a tab: the next project's hub opens on it too.
    let onTabPicked: (String) -> Void
    let onOpenDrawer: () -> Void
    let onOpenThread: (String) -> Void
    let onNewThread: () -> Void
    /// The Mac no longer lists this project.
    let onProjectGone: () -> Void
    /// Carry on writing a new-thread draft, by its id (`HubDrafts.swift`).
    var onOpenDraft: (String) -> Void = { _ in }
    /// Read an archived thread (from the Archived view).
    var onOpenArchived: (ThreadInfo) -> Void = { _ in }
    /// A live thread left the list for the archive (from its row's menu).
    var onThreadArchived: (String) -> Void = { _ in }

    @State private var pickedTab: String?
    /// The Threads tab shows the project's archived threads.
    @State private var showArchived = false
    /// Whether the floating `+ New thread` button shows its label (top of the list) or just `+`.
    @State private var newThreadExpanded = true
    @State private var showCustomize = false
    @State private var showCommands = false

    var body: some View {
        let projects = machine.projects
        let info = projects.first { $0.path == project }
        let name = info?.name
            ?? (isProjectlessKey(project) ? Strings.noProjectName : (project.trimmingTrailingSlashes as NSString).lastPathComponent)
        let panels = machine.projectPanels(project)
        let defaultOrder = [threadsTab] + panels.map(\.show)
        let order = resolveTabOrder(
            saved: tabPrefs.order(hostId: machine.hostId, project: project), available: defaultOrder)
        let tabs = splitTabs(order)
        let selected = (pickedTab ?? carriedTab).flatMap { order.contains($0) ? $0 : nil } ?? threadsTab
        let selectedPanel = panels.first { $0.show == selected }
        let barVisible = !panels.isEmpty
        let panelView = selectedPanel.flatMap { projectPanelHost(machine, project).live[$0.show] }
        let commands = panelView?.commands ?? []
        NavigationStack {
            VStack(spacing: 0) {
                ZStack(alignment: .bottom) {
                    if let selectedPanel {
                        ProjectPanelView(
                            machine: machine, project: project, panel: selectedPanel, bottomPadding: barVisible ? 84 : 0)
                    } else if let info {
                        ThreadsTab(
                            machine: machine, project: info, tabPrefs: tabPrefs,
                            activeThreadId: activeThreadId, bottomRoom: barVisible ? 150 : 96,
                            showArchived: $showArchived,
                            newThreadExpanded: $newThreadExpanded,
                            onOpenThread: onOpenThread, onOpenDraft: onOpenDraft, onOpenArchived: onOpenArchived,
                            onThreadArchived: onThreadArchived)
                    } else if projects.isEmpty && !machine.connection.isConnected {
                        PulsingDot(size: 10, color: HalColors.textFaint, label: Strings.loading)
                            .frame(width: 10, height: 10)
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                    } else {
                        EmptyState(title: Strings.threadsEmpty)
                    }
                    if barVisible || (selectedPanel == nil && info != nil) {
                        VStack(spacing: 0) {
                            LinearGradient(
                                colors: [HalColors.canvasBottom.opacity(0), HalColors.canvasBottom],
                                startPoint: .top, endPoint: .bottom
                            )
                            .frame(height: 36)
                            HalColors.canvasBottom.frame(height: 52)
                        }
                        .ignoresSafeArea(.container, edges: .bottom)
                        .allowsHitTesting(false)
                    }
                    VStack(alignment: .trailing, spacing: 12) {
                        ArchiveUndoBar(machine: machine, project: project)
                        if selectedPanel == nil && info != nil && !(showArchived && machine.supportsArchive) {
                            NewThreadButton(expanded: newThreadExpanded) {
                                Haptics.click()
                                onNewThread()
                            }
                            .padding(.trailing, 16)
                        }
                        if barVisible {
                            FloatingTabBar(
                                machine: machine, project: info, tabs: tabs, panels: panels, selected: selected,
                                onSelect: { tab in
                                    Haptics.click()
                                    pickedTab = tab
                                    onTabPicked(tab)
                                },
                                onCustomize: {
                                    Haptics.longPress()
                                    showCustomize = true
                                }
                            )
                            .frame(maxWidth: .infinity)
                        }
                    }
                    .padding(.bottom, 8)
                    .animation(.easeOut(duration: 0.2), value: machine.archiveUndo)
                }
                .frame(maxHeight: .infinity)
            }
            // Over the top, taking no room: it never moves what's under a finger (#592).
            .overlay(alignment: .top) { ConnectionBanner(machine: machine) }
            .background(HalCanvas())
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button(action: onOpenDrawer) {
                        Image(systemName: "line.3.horizontal")
                            .foregroundStyle(HalColors.textMuted)
                    }
                    .accessibilityLabel(Strings.openDrawer)
                    .accessibilityIdentifier("hub.drawer")
                }
                ToolbarItem(placement: .principal) {
                    Button(action: onOpenDrawer) {
                        HStack(spacing: 8) {
                            if isProjectlessKey(project) {
                                NoProjectIcon(size: 26)
                            } else if let info {
                                ProjectAvatar(project: info, size: 26)
                            }
                            VStack(alignment: .leading, spacing: 0) {
                                Text(name)
                                    .font(.headline)
                                    .foregroundStyle(HalColors.text)
                                    .lineLimit(1)
                                    .accessibilityIdentifier("hub.title")
                                if let subtitle = selectedPanel?.title ?? (showMacName ? machine.displayName : nil) {
                                    Text(subtitle)
                                        .font(.caption2)
                                        .foregroundStyle(HalColors.textFaint)
                                        .lineLimit(1)
                                }
                            }
                            Image(systemName: "chevron.down")
                                .font(.caption2.weight(.semibold))
                                .foregroundStyle(HalColors.textFaint)
                        }
                    }
                    .buttonStyle(.plain)
                    .accessibilityHint(Strings.switchProject)
                }
                ToolbarItemGroup(placement: .topBarTrailing) {
                    if selectedPanel != nil && !commands.isEmpty {
                        PanelCommandsButton {
                            Haptics.click()
                            showCommands = true
                        }
                    }
                    if barVisible {
                        Button {
                            Haptics.click()
                            showCustomize = true
                        } label: {
                            Image(systemName: "slider.horizontal.3")
                                .foregroundStyle(HalColors.textMuted)
                        }
                        .accessibilityLabel(PluginStrings.customizeTabs)
                        .accessibilityIdentifier("hub.customize")
                    }
                }
            }
        }
        .environment(\.halMachine, machine)
        .sheet(isPresented: $showCustomize) {
            CustomizeTabsSheet(
                machine: machine, order: order, defaultOrder: defaultOrder, panels: panels
            ) { tabPrefs.setOrder(hostId: machine.hostId, project: project, order: $0, default: defaultOrder) }
        }
        .sheet(isPresented: $showCommands) {
            if let selectedPanel, let panelView {
                PanelCommandsSheet(title: selectedPanel.title, commands: commands) {
                    machine.plugins.runCommand(panelView.handle, $0.name)
                }
            }
        }
        .onChange(of: commands.isEmpty) { _, empty in if empty { showCommands = false } }
        // Another project's hub doesn't offer this one's Undo.
        .onDisappear { if machine.archiveUndo?.project == project { machine.archiveUndo = nil } }
        .onChange(of: projects.map(\.path)) { _, paths in
            if !paths.isEmpty && !paths.contains(project) { onProjectGone() }
        }
    }
}

/// The Threads tab: a search field and the sort and filter chips, then the
/// threads.
private struct ThreadsTab: View {
    let machine: Machine
    let project: ProjectInfo
    let tabPrefs: ProjectTabPrefs
    let activeThreadId: String?
    /// Room under the list for the floating controls.
    let bottomRoom: CGFloat
    @Binding var showArchived: Bool
    @Binding var newThreadExpanded: Bool
    let onOpenThread: (String) -> Void
    let onOpenDraft: (String) -> Void
    let onOpenArchived: (ThreadInfo) -> Void
    let onThreadArchived: (String) -> Void

    @State private var query = ""
    @State private var activeOnly = false
    /// The Archived view's list, made the first time it shows.
    @State private var archivedList: ArchivedListModel?
    @State private var archiveRequest: ArchiveRequest?

    var body: some View {
        let archiving = showArchived && machine.supportsArchive
        ScrollView {
            LazyVStack(spacing: 0) {
                if machine.supportsArchive {
                    ThreadsModePicker(archived: $showArchived)
                        .padding(.horizontal, 16)
                        .padding(.top, 12)
                }
                SearchField(query: $query, prompt: archiving ? Strings.searchArchived : Strings.searchThreads)
                    .padding(.horizontal, 16)
                    .padding(.top, 12)
                if archiving, let archivedList {
                    HalDivider().padding(.top, 12)
                    ArchivedThreadRows(machine: machine, model: archivedList, typed: query, onOpen: onOpenArchived)
                } else if !archiving {
                    liveRows
                }
            }
            .padding(.bottom, bottomRoom)
        }
        .onScrollGeometryChange(for: Bool.self) { geometry in
            isNewThreadButtonExpanded(scrollOffsetY: geometry.contentOffset.y + geometry.contentInsets.top)
        } action: { _, expanded in
            newThreadExpanded = expanded
        }
        .onAppear { newThreadExpanded = true }
        .accessibilityIdentifier("hub.threads")
        .scrollDismissesKeyboard(.immediately)
        .archivedListAlerts(machine: machine, model: archivedList)
        .archiveAction(machine: machine, request: $archiveRequest, onDone: onThreadArchived)
        .onChange(of: archiving, initial: true) { _, now in
            guard now else { return }
            if archivedList == nil { archivedList = ArchivedListModel(service: machine, project: project.path) }
            archivedList?.show(query: query)
        }
        .onChange(of: query) { _, text in if archiving { archivedList?.setQuery(text) } }
        .onChange(of: machine.archiveRevision) { _, _ in if archiving { archivedList?.reload() } }
        .onDisappear { archivedList?.close() }
    }

    @ViewBuilder private var liveRows: some View {
        let threads = machine.threads
        let all = threadRows(project, threads)
        let activeCount = all.count(where: isActiveRow)
        let sort = tabPrefs.sort
        let rows = hubThreadRows(
            project, threads, query: query, sort: sort, activeOnly: activeOnly && activeCount > 0,
            expanded: tabPrefs.expandedThreads(hostId: machine.hostId))
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                Menu {
                    Picker(Strings.sortTitle, selection: Binding(get: { sort }, set: tabPrefs.setSort)) {
                        ForEach(ThreadSort.allCases) { Text(Strings.sortLabel($0)).tag($0) }
                    }
                } label: {
                    HubChip(
                        label: Strings.sortLabel(sort), selected: true,
                        leading: "arrow.up.arrow.down", trailing: "chevron.down")
                }
                .accessibilityIdentifier("hub.sort")
                if activeCount > 0 {
                    Button {
                        Haptics.click()
                        activeOnly.toggle()
                    } label: {
                        HubChip(label: Strings.activeFilter(activeCount), selected: activeOnly)
                    }
                    .buttonStyle(.plain)
                    .accessibilityAddTraits(activeOnly ? .isSelected : [])
                    .accessibilityIdentifier("hub.active")
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
        }
        HalDivider()
        HubDraftRows(
            machine: machine, project: project.path, query: query, activeOnly: activeOnly && activeCount > 0,
            onOpen: onOpenDraft)
        ForEach(rows, id: \.thread.id) { row in
            HubThreadRow(
                row: row, selected: row.thread.id == activeThreadId,
                draft: DraftStore.shared.threadDraft(hostId: machine.hostId, threadId: row.thread.id),
                onToggleFold: {
                    Haptics.click()
                    tabPrefs.setThreadExpanded(
                        hostId: machine.hostId, threadId: row.thread.id, expand: row.isFolded,
                        threads: threads)
                },
                onOpen: {
                    Haptics.click()
                    onOpenThread(row.thread.id)
                },
                onArchive: machine.supportsArchive
                    ? {
                    archiveRequest = ArchiveRequest(
                        thread: row.thread.id, title: row.thread.title, project: row.thread.project)
                } : nil)
            HalDivider()
        }
        if rows.isEmpty {
            Text(all.isEmpty ? Strings.threadsEmpty : Strings.noMatches)
                .font(.subheadline)
                .foregroundStyle(HalColors.textFaint)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 20)
                .padding(.vertical, 24)
        }
    }
}

private struct SearchField: View {
    @Binding var query: String
    var prompt = Strings.searchThreads

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "magnifyingglass").foregroundStyle(HalColors.textFaint)
            TextField(prompt, text: $query)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .submitLabel(.search)
                .foregroundStyle(HalColors.text)
                .accessibilityIdentifier("hub.search")
            if !query.isEmpty {
                Button {
                    Haptics.click()
                    query = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(HalColors.textFaint)
                        .frame(width: 44, height: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(Strings.clearSearch)
            }
        }
        .padding(.leading, 14)
        .padding(.trailing, query.isEmpty ? 14 : 2)
        .frame(minHeight: 44)
        .background(HalColors.surface, in: RoundedRectangle(cornerRadius: HalRadii.control))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.control).strokeBorder(HalColors.border))
    }
}

private struct HubChip: View {
    let label: String
    let selected: Bool
    var leading: String?
    var trailing: String?

    var body: some View {
        let tint = selected ? HalColors.accent : HalColors.textMuted
        HStack(spacing: 6) {
            if let leading { Image(systemName: leading).font(.caption) }
            Text(label).font(.subheadline.weight(selected ? .semibold : .medium))
            if let trailing { Image(systemName: trailing).font(.caption2.weight(.semibold)) }
        }
        .foregroundStyle(tint)
        .padding(.horizontal, 12)
        .frame(minHeight: 34)
        .background(selected ? HalColors.accentSoft : .clear, in: RoundedRectangle(cornerRadius: HalRadii.control))
        .overlay(
            RoundedRectangle(cornerRadius: HalRadii.control)
                .strokeBorder(selected ? HalColors.accent.opacity(0.45) : HalColors.border))
        // Expand interactive hit target to 44 pt without inflating visual height.
        .padding(.vertical, 5)
        .contentShape(Rectangle())
        .padding(.vertical, -5)
    }
}

/// A thread in the hub: its title and how long ago full-width on row 1, then
/// its state, branch and model (plus any unsent draft preview), its background
/// work, the fold of its subthreads, and its turn state on the trailing edge.
private struct HubThreadRow: View {
    let row: ThreadRow
    let selected: Bool
    let draft: String?
    let onToggleFold: () -> Void
    let onOpen: () -> Void
    /// Archive it (nil with an older Mac).
    var onArchive: (() -> Void)?

    var body: some View {
        let thread = row.thread
        let hasBg = hasBackgroundWork(thread)
        let subthreads = row.subthreadsRollup
        let hasStatus = isActiveRow(row)
        let hasMeta =
            thread.needsInput || thread.running || subthreads.hasActivity
            || !(thread.branch?.isEmpty ?? true) || !(thread.modelName?.isEmpty ?? true)
        let hasBottom = draft != nil || hasMeta || hasBg || hasStatus || row.subthreads > 0
        Button(action: onOpen) {
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(thread.title ?? Strings.untitledThread)
                        .font(.body.weight(thread.unseen || thread.needsInput ? .semibold : .medium))
                        .foregroundStyle(HalColors.text)
                        .lineLimit(2)
                        .multilineTextAlignment(.leading)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if thread.background {
                        Image(systemName: "bell.slash")
                            .font(.caption)
                            .foregroundStyle(HalColors.textFaint)
                            .accessibilityLabel(Strings.backgroundThread)
                    }
                    Text(shortRelativeTime(thread.updatedAt))
                        .font(.caption)
                        .foregroundStyle(HalColors.textFaint)
                }
                if let draft {
                    if hasMeta {
                        ThreadMeta(thread: thread, subthreads: subthreads)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    HStack(alignment: .bottom, spacing: 8) {
                        HubDraftLine(text: draft)
                            .frame(maxWidth: .infinity, minHeight: row.subthreads > 0 ? 28 : 0, alignment: .leading)
                        if hasBg { BackgroundStatusChips(thread: thread).frame(minHeight: row.subthreads > 0 ? 28 : 0) }
                        if row.subthreads > 0 {
                            SubthreadFoldPill(row: row).hidden().accessibilityHidden(true)
                        }
                        if hasStatus {
                            ThreadStatusIcon(thread: thread, subthreads: subthreads)
                                .frame(minHeight: row.subthreads > 0 ? 28 : 0)
                        }
                    }
                } else if hasBottom {
                    HStack(alignment: .bottom, spacing: 8) {
                        Group {
                            if hasMeta {
                                ThreadMeta(thread: thread, subthreads: subthreads)
                            } else {
                                Color.clear.frame(height: 0)
                            }
                        }
                        .frame(maxWidth: .infinity, minHeight: row.subthreads > 0 ? 28 : 0, alignment: .leading)
                        if hasBg { BackgroundStatusChips(thread: thread).frame(minHeight: row.subthreads > 0 ? 28 : 0) }
                        if row.subthreads > 0 {
                            SubthreadFoldPill(row: row).hidden().accessibilityHidden(true)
                        }
                        if hasStatus {
                            ThreadStatusIcon(thread: thread, subthreads: subthreads)
                                .frame(minHeight: row.subthreads > 0 ? 28 : 0)
                        }
                    }
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .modifier(ArchiveMenu(onArchive: onArchive))
        .accessibilityIdentifier("hub.thread")
        // Sibling button overlaid onto its exact reserved slot in row 2, so
        // tapping it toggles fold without nesting a Button inside a Button.
        .overlay(alignment: .bottomTrailing) {
            if row.subthreads > 0 {
                HStack(alignment: .center, spacing: 8) {
                    SubthreadFoldButton(row: row, action: onToggleFold)
                    if hasStatus {
                        ThreadStatusIcon(thread: thread, subthreads: subthreads)
                            .frame(minHeight: 28)
                            .hidden()
                            .allowsHitTesting(false)
                            .accessibilityHidden(true)
                    }
                }
            }
        }
        .padding(.leading, 16 + CGFloat(row.depth) * 18)
        .padding(.trailing, 16)
        .padding(.vertical, 12)
        .frame(minHeight: 64)
        .background(thread.needsInput ? HalColors.warningSoft : selected ? HalColors.selection : .clear)
    }
}

/// A live row's long-press menu and VoiceOver action: Archive.
private struct ArchiveMenu: ViewModifier {
    let onArchive: (() -> Void)?

    func body(content: Content) -> some View {
        if let onArchive {
            content
                .contextMenu {
                    Button(action: onArchive) { Label(Strings.archive, systemImage: "archivebox") }
                        .accessibilityIdentifier("hub.archive")
                }
                .accessibilityAction(named: Strings.archive, onArchive)
        } else {
            content
        }
    }
}

/// `Draft` badge and one-line preview under a thread with unsent composer text.
private struct HubDraftLine: View {
    let text: String

    var body: some View {
        HStack(spacing: 6) {
            HalPill(text: Strings.draft, fg: HalColors.accent, bg: HalColors.accentSoft)
            Text(draftPreview(text))
                .font(.footnote)
                .foregroundStyle(HalColors.textMuted)
                .lineLimit(1)
        }
    }
}

/// Visual pill of `SubthreadFoldButton`, also used to reserve its exact width in row 2.
private struct SubthreadFoldPill: View {
    let row: ThreadRow

    var body: some View {
        HStack(spacing: 2) {
            Image(systemName: row.isFolded ? "chevron.right" : "chevron.down")
                .font(.caption.weight(.semibold))
            if row.isFolded { Text("\(row.hidden)").font(.caption).lineLimit(1) }
        }
        .foregroundStyle(HalColors.textMuted)
        .padding(.horizontal, 8)
        .padding(.vertical, 2)
        .frame(minWidth: 34, minHeight: 28)
        .background(HalColors.surfaceRaised, in: Capsule())
        .overlay(Capsule().strokeBorder(HalColors.border))
        // Never squeezed by the status marks beside it.
        .fixedSize()
    }
}

/// The pill on a parent thread: folds its subthreads, or shows how many are hidden.
private struct SubthreadFoldButton: View {
    let row: ThreadRow
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            SubthreadFoldPill(row: row)
                // A bigger target than it looks (44 pt).
                .padding(8)
                .contentShape(Rectangle())
                .padding(-8)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(row.isFolded ? Strings.expandSubthreads(row.hidden) : Strings.collapseSubthreads)
        .accessibilityIdentifier("hub.fold")
    }
}

/// A thread's state pill, branch and model, when it has any.
private struct ThreadMeta: View {
    let thread: ThreadInfo
    var subthreads: SubthreadRollup = .none
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let status: (String, Color)? =
            if thread.needsInput {
                (Strings.hubWaiting, HalColors.warning)
            } else if thread.running {
                (Strings.hubRunning, HalColors.info)
            } else if subthreads.needsInput > 0 {
                (Strings.hubSubthreadWaiting, HalColors.warning)
            } else if subthreads.working > 0 {
                (Strings.subthreadsWorking(subthreads.working), HalColors.info)
            } else {
                nil
            }
        let branch = thread.branch.flatMap { $0.isEmpty ? nil : $0 }
        let model = thread.modelName.flatMap { $0.isEmpty ? nil : $0 }
        // At accessibility sizes, the status over the branch and model rather
        // than all squeezed into one line.
        let stacked = typeSize.isAccessibilitySize
        let layout = stacked ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2)) : AnyLayout(HStackLayout(spacing: 6))
        layout {
            if let (label, color) = status {
                Text(label)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(color)
                    // One line, shrinking rather than wrapping into a tower or
                    // pushing the row wider than the screen.
                    .lineLimit(1)
                    .minimumScaleFactor(0.6)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(color.opacity(0.16), in: RoundedRectangle(cornerRadius: HalRadii.badge))
            }
            HStack(spacing: 6) {
                if let branch {
                    HStack(spacing: 4) {
                        WorktreeIcon(status: thread.worktreeStatus).font(.caption2)
                        Text(branch)
                            .font(.caption.monospaced())
                            .foregroundStyle(HalColors.textFaint)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                }
                if let model {
                    if branch != nil {
                        Text("·").font(.caption).foregroundStyle(HalColors.textFaint)
                            .accessibilityHidden(true)
                    }
                    Text(model)
                        .font(.caption)
                        .foregroundStyle(HalColors.textFaint)
                        .lineLimit(1)
                }
            }
        }
    }
}

/// Scroll distance before the floating `+ New thread` pill collapses to a `+` circle.
let newThreadCollapseThreshold: CGFloat = 48

/// Show the full `+ New thread` label near the top of the list; collapse to `+` once scrolled down.
func isNewThreadButtonExpanded(
    scrollOffsetY: CGFloat,
    threshold: CGFloat = newThreadCollapseThreshold
) -> Bool {
    scrollOffsetY < threshold
}

/// The floating `+ New thread` button: full pill at the top of the list, a `+` circle once scrolled.
private struct NewThreadButton: View {
    let expanded: Bool
    let action: () -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Button(action: action) {
            HStack(spacing: expanded ? 6 : 0) {
                Image(systemName: "plus")
                    .font(.subheadline.weight(.semibold))
                if expanded {
                    Text(Strings.newThread)
                        .font(.subheadline.weight(.semibold))
                        .lineLimit(1)
                        .fixedSize()
                        .transition(.opacity)
                }
            }
            .foregroundStyle(HalColors.onAccent)
            .padding(.leading, expanded ? 18 : 10)
            .padding(.trailing, expanded ? 22 : 10)
            .padding(.vertical, 10)
            .frame(minWidth: 52, minHeight: 52)
            .background(HalColors.accent, in: Capsule())
            .clipShape(Capsule())
            .shadow(color: .black.opacity(0.2), radius: 8, y: 3)
        }
        .buttonStyle(.plain)
        .animation(reduceMotion ? nil : .snappy(duration: 0.24, extraBounce: 0), value: expanded)
        .accessibilityLabel(Strings.newThread)
        .uiTestValue(expanded ? "expanded" : "collapsed")
        .accessibilityIdentifier("hub.newThread")
    }
}

private enum TabAttention { case none, needsInput, unseen }

/// Subtle press feedback for slots in `FloatingTabBar`.
private struct TabSlotPressStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .opacity(configuration.isPressed ? 0.72 : 1)
            .scaleEffect(configuration.isPressed ? 0.96 : 1)
            .animation(.easeOut(duration: 0.12), value: configuration.isPressed)
    }
}

/// One tab slot button: tap selects, long-press opens Customize without selecting.
private struct TabSlotButton<Icon: View>: View {
    let title: String
    let selected: Bool
    let labelTint: Color
    let iconTint: Color
    let accessibilityLabel: String?
    let onSelect: () -> Void
    let onCustomize: () -> Void
    @ViewBuilder let icon: () -> Icon
    @State private var longPressed = false

    var body: some View {
        Button {
            if longPressed {
                longPressed = false
                return
            }
            onSelect()
        } label: {
            FloatingTabSlotLabel(
                title: title, selected: selected, labelTint: labelTint, iconTint: iconTint, icon: icon)
        }
        .buttonStyle(TabSlotPressStyle())
        .simultaneousGesture(
            LongPressGesture(minimumDuration: 0.5).onEnded { _ in
                longPressed = true
                onCustomize()
            }
        )
        .accessibilityElement(children: .combine)
        .accessibilityLabel(accessibilityLabel ?? title)
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
        .accessibilityAction(named: PluginStrings.customizeTabs, onCustomize)
        .accessibilityIdentifier("hub.tab")
    }
}

private struct FloatingTabSlotLabel<Icon: View>: View {
    let title: String
    let selected: Bool
    let labelTint: Color
    let iconTint: Color
    @ViewBuilder let icon: () -> Icon
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        VStack(spacing: 2) {
            icon()
                .font(.system(size: 17))
                .foregroundStyle(iconTint)
                .frame(width: 22, height: 22)
            // Capped, as UITabBar's are: the slots share the bar width. A long
            // press shows the label large (the large content viewer).
            Text(title)
                .font(.caption2.weight(selected ? .semibold : .medium))
                .foregroundStyle(labelTint)
                .lineLimit(1)
                .dynamicTypeSize(...DynamicTypeSize.xLarge)
                .padding(.horizontal, 4)
        }
        .accessibilityShowsLargeContentViewer()
        .frame(maxWidth: .infinity, minHeight: 48)
        .background(selected ? HalColors.accentSoft : .clear, in: Capsule())
        .overlay {
            if selected && scheme == .light {
                Capsule().strokeBorder(HalColors.accent.opacity(0.5), lineWidth: 1)
            }
        }
        .contentShape(Capsule())
    }
}

/// The floating capsule of tabs: Threads and the project's panels, `More`
/// taking the last slot when they don't all fit.
private struct FloatingTabBar: View {
    let machine: Machine
    let project: ProjectInfo?
    let tabs: (bar: [String], overflow: [String])
    let panels: [PanelInfo]
    let selected: String
    let onSelect: (String) -> Void
    /// A long press on any tab: Customize tabs.
    let onCustomize: () -> Void
    @Environment(\.colorScheme) private var scheme
    @Environment(\.halVariant) private var variant

    var body: some View {
        let threadsAttention: TabAttention = {
            guard selected != threadsTab, let project else { return .none }
            let mine = threadRows(project, machine.threads)
            if mine.contains(where: { $0.thread.needsInput }) { return .needsInput }
            if mine.contains(where: { $0.thread.unseen }) { return .unseen }
            return .none
        }()
        let isGlass = scheme == .dark && variant == .glass
        HStack(spacing: 2) {
            ForEach(tabs.bar, id: \.self) { tab in
                let isSelected = tab == selected
                let labelTint = slotLabelTint(selected: isSelected)
                let iconTint = slotIconTint(selected: isSelected)
                let attention: TabAttention = tab == threadsTab ? threadsAttention : .none
                let news: String? =
                    switch attention {
                    case .needsInput: Strings.hubThreadsNeedsInput
                    case .unseen: Strings.hubThreadsUnseen
                    case .none: nil
                    }
                TabSlotButton(
                    title: title(tab), selected: isSelected, labelTint: labelTint, iconTint: iconTint,
                    accessibilityLabel: news, onSelect: { onSelect(tab) }, onCustomize: onCustomize
                ) {
                    tabIcon(tab, tint: iconTint, attention: attention)
                }
            }
            if !tabs.overflow.isEmpty {
                let moreSelected = tabs.overflow.contains(selected)
                let moreLabelTint = slotLabelTint(selected: moreSelected)
                let moreIconTint = slotIconTint(selected: moreSelected)
                Menu {
                    ForEach(tabs.overflow, id: \.self) { tab in
                        Button {
                            onSelect(tab)
                        } label: {
                            Label {
                                Text(title(tab))
                            } icon: {
                                tabIcon(tab, tint: HalColors.textMuted, attention: .none)
                            }
                        }
                    }
                    Divider()
                    Button(action: onCustomize) {
                        Label(PluginStrings.customizeTabs, systemImage: "slider.horizontal.3")
                    }
                } label: {
                    FloatingTabSlotLabel(
                        title: Strings.tabMore, selected: moreSelected,
                        labelTint: moreLabelTint, iconTint: moreIconTint
                    ) {
                        Image(systemName: "ellipsis")
                    }
                }
                .accessibilityIdentifier("hub.tabMore")
            }
        }
        .padding(4)
        .frame(maxWidth: 460)
        .background {
            if isGlass {
                Capsule().fill(.ultraThinMaterial)
                    .overlay(Capsule().fill(HalColors.menuBg.opacity(0.85)))
            } else {
                Capsule().fill(HalColors.menuBg)
            }
        }
        .overlay(Capsule().strokeBorder(scheme == .light ? HalColors.border : HalColors.borderStrong))
        .shadow(color: .black.opacity(0.15), radius: 10, y: 4)
        .padding(.horizontal, 16)
    }

    private func slotLabelTint(selected: Bool) -> Color {
        guard selected else { return HalColors.textMuted }
        return scheme == .light ? HalColors.text : HalColors.accent
    }

    private func slotIconTint(selected: Bool) -> Color {
        guard selected else { return HalColors.textMuted }
        return scheme == .light ? HalColors.accentHover : HalColors.accent
    }

    private func title(_ tab: String) -> String {
        tab == threadsTab ? Strings.tabThreads : panels.first { $0.show == tab }?.title ?? tab
    }

    @ViewBuilder private func tabIcon(_ tab: String, tint: Color, attention: TabAttention) -> some View {
        ZStack(alignment: .topTrailing) {
            if tab == threadsTab {
                Image(systemName: "bubble.left.and.bubble.right")
            } else {
                PanelIcon(machine: machine, panel: panels.first { $0.show == tab }, size: 19, tint: tint)
            }
            if attention != .none {
                Circle()
                    .fill(attention == .needsInput ? HalColors.warning : HalColors.success)
                    .frame(width: 8, height: 8)
                    .padding(1.5)
                    .background(HalColors.menuBg, in: Circle())
                    .offset(x: 5, y: -3)
            }
        }
    }
}
