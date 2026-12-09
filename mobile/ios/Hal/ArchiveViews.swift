import SwiftUI

extension View {
    /// Archives the thread `request` names when it's set: one running or
    /// waiting on the user asks first whether to stop it. `onDone` hears the
    /// thread once it left the live list (archived, or dropped as empty).
    func archiveAction(
        machine: Machine, request: Binding<ArchiveRequest?>, onDone: @escaping (String) -> Void
    ) -> some View {
        modifier(ArchiveActionModifier(machine: machine, request: request, onDone: onDone))
    }

    /// The Archived view's questions: Delete's confirmation, and a Restore
    /// or Delete the Mac refused. On the list's scroll view, not in its lazy
    /// stack, so they show whichever rows are built.
    func archivedListAlerts(machine: Machine, model: ArchivedListModel?) -> some View {
        modifier(ArchivedListAlerts(machine: machine, model: model))
    }
}

private struct ArchiveActionModifier: ViewModifier {
    let machine: Machine
    @Binding var request: ArchiveRequest?
    let onDone: (String) -> Void
    /// The busy thread the alert asks about.
    @State private var confirming: ArchiveRequest?

    func body(content: Content) -> some View {
        content
            .onChange(of: request) { _, next in
                guard let next else { return }
                request = nil
                run(next, force: false)
            }
            .alert(
                Strings.archiveBusyTitle,
                isPresented: Binding(get: { confirming != nil }, set: { if !$0 { confirming = nil } }),
                presenting: confirming
            ) { asked in
                Button(Strings.stopAndArchive, role: .destructive) {
                    Haptics.reject()
                    run(asked, force: true)
                }
                .accessibilityIdentifier("archive.confirm")
                Button(Strings.cancel, role: .cancel) {}
            } message: { _ in
                Text(Strings.archiveBusyBody)
            }
    }

    private func run(_ asked: ArchiveRequest, force: Bool) {
        let machine = machine
        Task { @MainActor in
            switch await machine.archive(asked, force: force) {
            case .archived, .dropped:
                Haptics.confirm()
                onDone(asked.thread)
            case .busy:
                confirming = asked
            case .failed(let why):
                machine.tell(why)
            }
        }
    }
}

private struct ArchivedListAlerts: ViewModifier {
    let machine: Machine
    let model: ArchivedListModel?

    func body(content: Content) -> some View {
        content
            .alert(
                Strings.deleteThreadTitle,
                isPresented: Binding(
                    get: { model?.deleting != nil }, set: { if !$0 { model?.deleting = nil } }),
                presenting: model?.deleting
            ) { thread in
                Button(Strings.delete, role: .destructive) {
                    guard let model else { return }
                    // The alert clears `deleting` as it closes: the thread it asked about.
                    Task { @MainActor in
                        if await model.delete(thread) == .done {
                            Haptics.reject()
                            machine.tell(Strings.threadDeleted)
                        }
                    }
                }
                .accessibilityIdentifier("archived.confirmDelete")
                Button(Strings.cancel, role: .cancel) {}
            } message: { _ in
                Text(Strings.deleteThreadBody)
            }
            .alert(
                model?.problem ?? "",
                isPresented: Binding(get: { model?.problem != nil }, set: { if !$0 { model?.problem = nil } })
            ) {
                Button(Strings.close, role: .cancel) {}
            }
    }
}

/// "Thread archived · Undo" over `project`'s hub's floating controls, for
/// a few seconds (longer with VoiceOver, which announces it).
struct ArchiveUndoBar: View {
    let machine: Machine
    let project: String
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        if let undo = machine.archiveUndo, undo.project == nil || undo.project == project {
            let large = typeSize.isAccessibilitySize
            let layout =
                large
                ? AnyLayout(VStackLayout(alignment: .leading, spacing: 6)) : AnyLayout(HStackLayout(spacing: 12))
            layout {
                HStack(spacing: 10) {
                    Image(systemName: "archivebox")
                        .font(.callout)
                        .dynamicTypeSize(...DynamicTypeSize.accessibility2)
                        .foregroundStyle(HalColors.appBg.opacity(0.8))
                        .accessibilityHidden(true)
                    Text(Strings.threadArchived)
                        .font(.callout)
                        .foregroundStyle(HalColors.appBg)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .frame(maxWidth: large ? nil : .infinity, alignment: .leading)
                Button {
                    Haptics.click()
                    machine.undoArchive(undo)
                } label: {
                    Text(Strings.undo)
                        .font(.callout.weight(.semibold))
                        .foregroundStyle(HalColors.appBg)
                        .lineLimit(1)
                        .fixedSize(horizontal: true, vertical: false)
                        .padding(.horizontal, 10)
                        .frame(minWidth: 44, minHeight: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .frame(maxWidth: large ? .infinity : nil, alignment: .trailing)
                .accessibilityIdentifier("hub.undoArchive")
            }
            .padding(.leading, 14)
            .padding(.trailing, 4)
            .padding(.vertical, large ? 8 : 6)
            .background(HalColors.text.opacity(0.96), in: RoundedRectangle(cornerRadius: HalRadii.menu))
            .shadow(color: .black.opacity(0.18), radius: 8, y: 3)
            .padding(.horizontal, 16)
            .transition(.opacity)
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("hub.archivedToast")
            .task(id: undo.seq) {
                let voiceOver = UIAccessibility.isVoiceOverRunning
                if voiceOver { AccessibilityNotification.Announcement(Strings.threadArchived).post() }
                try? await Task.sleep(for: .seconds(voiceOver ? 15 : 6))
                if !Task.isCancelled, machine.archiveUndo == undo { machine.archiveUndo = nil }
            }
        }
    }
}

/// The Threads tab's Active / Archived switch: a two-segment track in the
/// app's colors, as Android's.
struct ThreadsModePicker: View {
    @Binding var archived: Bool

    var body: some View {
        HStack(spacing: 2) {
            segment(Strings.threadsActive, selected: !archived, id: "hub.mode.active") { archived = false }
            segment(Strings.threadsArchived, selected: archived, id: "hub.mode.archived") { archived = true }
        }
        .padding(3)
        .background(HalColors.surfaceOpaque, in: RoundedRectangle(cornerRadius: HalRadii.control))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.control).strokeBorder(HalColors.border))
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Strings.threadsShowing)
        .accessibilityIdentifier("hub.archiveMode")
    }

    private func segment(_ title: String, selected: Bool, id: String, action: @escaping () -> Void) -> some View {
        let shape = RoundedRectangle(cornerRadius: HalRadii.item, style: .continuous)
        return Button {
            guard !selected else { return }
            Haptics.click()
            action()
        } label: {
            Text(title)
                .font(.subheadline.weight(selected ? .semibold : .medium))
                .foregroundStyle(selected ? HalColors.text : HalColors.textMuted)
                .lineLimit(1)
                .minimumScaleFactor(0.75)
                .dynamicTypeSize(...DynamicTypeSize.accessibility2)
                .frame(maxWidth: .infinity, minHeight: 38)
                .background(selected ? HalColors.accentSoft : .clear, in: shape)
                .overlay(shape.strokeBorder(selected ? HalColors.accent.opacity(0.45) : .clear, lineWidth: 1))
                .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier(id)
    }
}

/// The project's archived threads, under the Threads tab's search field:
/// tap one to read it, its menu to restore or delete it. Its alerts are
/// `archivedListAlerts`, outside the lazy stack.
struct ArchivedThreadRows: View {
    let machine: Machine
    let model: ArchivedListModel
    /// What the search field says now (the list may still show the last query's).
    let typed: String
    let onOpen: (ThreadInfo) -> Void

    var body: some View {
        switch model.phase {
        case .loading where model.threads.isEmpty:
            PulsingDot(size: 8, color: HalColors.textFaint, label: Strings.loading)
                .frame(width: 8, height: 8)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 32)
                .accessibilityIdentifier("archived.loading")
        case .failed(let why) where model.threads.isEmpty:
            VStack(spacing: 12) {
                Text(Strings.archivedCantLoad)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(HalColors.textMuted)
                Text(why)
                    .font(.footnote)
                    .foregroundStyle(HalColors.textFaint)
                    .multilineTextAlignment(.center)
                Button(Strings.retry) {
                    Haptics.click()
                    model.reload()
                }
                .buttonStyle(HalSecondaryButtonStyle(tint: HalColors.accent))
                .frame(maxWidth: 200)
                .accessibilityIdentifier("archived.retry")
            }
            .frame(maxWidth: .infinity)
            .padding(.horizontal, 24)
            .padding(.vertical, 24)
        default:
            if model.threads.isEmpty {
                Text(model.query.isEmpty && typed.isBlank ? Strings.archivedEmpty : Strings.archivedNoMatches)
                    .font(.subheadline)
                    .foregroundStyle(HalColors.textFaint)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 20)
                    .padding(.vertical, 24)
                    .accessibilityIdentifier("archived.empty")
            }
            ForEach(model.threads, id: \.id) { thread in
                ArchivedThreadRow(
                    thread: thread,
                    busy: model.busy.contains(thread.id),
                    onOpen: {
                        Haptics.click()
                        onOpen(thread)
                    },
                    onRestore: { restore(thread) },
                    onDelete: { model.deleting = thread }
                )
                .onAppear {
                    if thread.id == model.threads.last?.id && model.pageError == nil { model.loadMore() }
                }
                HalDivider()
            }
            if model.loadingMore {
                PulsingDot(size: 8, color: HalColors.textFaint, label: Strings.loading)
                    .frame(width: 8, height: 8)
                    .frame(maxWidth: .infinity)
                    .padding(16)
            } else if let why = model.pageError {
                Button {
                    Haptics.click()
                    model.loadMore()
                } label: {
                    (Text(why).foregroundStyle(HalColors.textFaint) + Text(" ")
                        + Text(Strings.retry).foregroundStyle(HalColors.accent).fontWeight(.medium))
                        .font(.footnote)
                        .multilineTextAlignment(.center)
                        .padding(.horizontal, 16)
                        .frame(maxWidth: .infinity, minHeight: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("archived.retryPage")
            }
        }
    }

    private func restore(_ thread: ThreadInfo) {
        Task { @MainActor in
            if await model.restore(thread) == .done {
                Haptics.confirm()
                machine.tell(Strings.threadRestored)
            }
        }
    }
}

/// An archived thread in the hub: its title and when it was archived, and
/// a menu to restore or delete it (also on a long press, and to VoiceOver).
private struct ArchivedThreadRow: View {
    let thread: ThreadInfo
    /// A Restore or Delete of it is on its way.
    let busy: Bool
    let onOpen: () -> Void
    let onRestore: () -> Void
    let onDelete: () -> Void

    var body: some View {
        let title = thread.title ?? Strings.untitledThread
        let when = thread.archivedAt.map { archivedWhen($0) }
        HStack(spacing: 4) {
            Button(action: onOpen) {
                HStack(alignment: .top, spacing: 12) {
                    Image(systemName: "archivebox")
                        .font(.subheadline)
                        .dynamicTypeSize(...DynamicTypeSize.accessibility2)
                        .foregroundStyle(HalColors.textFaint)
                        .padding(.top, 3)
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(title)
                            .font(.body.weight(.medium))
                            .foregroundStyle(HalColors.textMuted)
                            .lineLimit(2)
                            .multilineTextAlignment(.leading)
                        if let when {
                            Text(when)
                                .font(.caption)
                                .foregroundStyle(HalColors.textFaint)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityElement(children: .combine)
            // Not while one is on its way (as the menu, disabled meanwhile).
            .accessibilityActions {
                if !busy {
                    Button(Strings.restore, action: onRestore)
                    Button(Strings.delete, role: .destructive, action: onDelete)
                }
            }
            .accessibilityIdentifier("archived.thread")
            Menu {
                menu
            } label: {
                Image(systemName: "ellipsis")
                    .font(.subheadline.weight(.semibold))
                    .dynamicTypeSize(...DynamicTypeSize.accessibility2)
                    .foregroundStyle(HalColors.textMuted)
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
            }
            .disabled(busy)
            .accessibilityLabel(Strings.threadActionsFor(title))
            .accessibilityIdentifier("archived.menu")
        }
        .padding(.leading, 16)
        .padding(.trailing, 6)
        .padding(.vertical, 8)
        .frame(minHeight: 64)
        .opacity(busy ? 0.55 : 1)
        .contentShape(Rectangle())
        .contextMenu { if !busy { menu } }
    }

    @ViewBuilder private var menu: some View {
        Button(action: onRestore) { Label(Strings.restore, systemImage: "arrow.uturn.backward") }
            .accessibilityIdentifier("archived.restore")
        Button(role: .destructive, action: onDelete) { Label(Strings.delete, systemImage: "trash") }
            .accessibilityIdentifier("archived.delete")
    }
}

/// An archived thread, read only: its transcript (read further back as it
/// scrolls), and a bar with Restore and Delete in the composer's place.
/// Restored, it becomes the live conversation (`onRestored`); deleted, it goes.
struct ArchivedThreadScreen: View {
    let machine: Machine
    let threadId: String
    let archiveGen: UInt64
    let title: String?
    let archivedAt: Int64?
    let onBack: () -> Void
    let onRestored: () -> Void
    let onDeleted: () -> Void

    @State private var holder = ScreenModel<ArchivedThreadPieces>()

    var body: some View {
        Group {
            if let pieces = holder.model {
                ArchivedThreadContent(
                    machine: machine, model: pieces.model, gallery: pieces.gallery, fences: pieces.fences, title: title,
                    archivedAt: archivedAt, onBack: onBack, onRestored: onRestored, onDeleted: onDeleted)
            } else {
                HalColors.appBg
            }
        }
        .onAppear {
            guard holder.model == nil else { return }
            let model = ArchivedThreadModel(service: machine, thread: threadId, archiveGen: archiveGen)
            let transcript = model.transcript
            let pieces = ArchivedThreadPieces(
                model: model, gallery: GalleryState { threadImages(transcript.items) },
                fences: FenceHost(machine: machine))
            holder.set(pieces) { $0.close() }
            model.open()
        }
    }
}

/// What an archived thread's screen keeps while it's up.
@MainActor
final class ArchivedThreadPieces {
    let model: ArchivedThreadModel
    let gallery: GalleryState
    let fences: FenceHost

    init(model: ArchivedThreadModel, gallery: GalleryState, fences: FenceHost) {
        self.model = model
        self.gallery = gallery
        self.fences = fences
    }

    func close() {
        model.close()
        fences.dispose()
    }
}

private struct ArchivedThreadContent: View {
    let machine: Machine
    let model: ArchivedThreadModel
    let gallery: GalleryState
    let fences: FenceHost
    let title: String?
    let archivedAt: Int64?
    let onBack: () -> Void
    let onRestored: () -> Void
    let onDeleted: () -> Void

    @State private var confirmingDelete = false

    /// Retry under "Couldn't open", once reading it failed.
    private var retryOpen: (() -> Void)? {
        guard model.openFailed else { return nil }
        let model = model
        return { model.retry() }
    }

    var body: some View {
        @Bindable var gallery = gallery
        NavigationStack {
            VStack(spacing: 0) {
                TranscriptList(model: model, running: false, onRetry: retryOpen)
                    .safeAreaInset(edge: .bottom, spacing: 0) {
                        VStack(spacing: 8) {
                            if let toast = model.toast { ToastView(toast: toast) { model.toast = nil } }
                            ArchivedBar(
                                busy: model.busy, connected: machine.connection.isConnected,
                                onRestore: restore, onDelete: { confirmingDelete = true })
                        }
                        .padding(.top, 8)
                        .background {
                            VStack(spacing: 0) {
                                LinearGradient(
                                    colors: [HalColors.canvasBottom.opacity(0), HalColors.canvasBottom],
                                    startPoint: .top, endPoint: .bottom
                                )
                                .frame(height: 28)
                                HalColors.canvasBottom.frame(maxHeight: .infinity)
                            }
                            .ignoresSafeArea(.container, edges: .bottom)
                            .allowsHitTesting(false)
                        }
                    }
            }
            // Over the top, taking no room: it never moves what's under a finger (#592).
            .overlay(alignment: .top) { ConnectionBanner(machine: machine) }
            .background(HalCanvas())
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button(action: onBack) {
                        Image(systemName: "chevron.backward")
                            .foregroundStyle(HalColors.textMuted)
                    }
                    .accessibilityLabel(Strings.backToProject)
                    .accessibilityIdentifier("thread.back")
                }
                ToolbarItem(placement: .principal) {
                    VStack(spacing: 0) {
                        Text(title ?? Strings.untitledThread)
                            .font(.headline)
                            .foregroundStyle(HalColors.text)
                            .lineLimit(1)
                        HStack(spacing: 4) {
                            Image(systemName: "archivebox").imageScale(.small).accessibilityHidden(true)
                            Text(archivedAt.map { archivedWhen($0) } ?? Strings.archivedThread)
                        }
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(HalColors.textFaint)
                        .lineLimit(1)
                        .accessibilityIdentifier("archived.state")
                    }
                    .accessibilityElement(children: .combine)
                }
            }
        }
        .environment(\.halMachine, machine)
        .environment(gallery)
        .environment(\.fenceHost, fences)
        .environment(\.openURL, OpenURLAction { gallery.openLink($0, web: machine.openLink) })
        .vectorViewer(Binding(get: { fences.expanded }, set: { fences.expanded = $0 }))
        .fullScreenCover(isPresented: $gallery.isOpen) {
            ImageViewer(gallery: gallery).environment(\.halMachine, machine)
        }
        // Couldn't be read while disconnected: read it once the Mac is back.
        .onChange(of: machine.connection.isConnected) { _, connected in
            if connected { model.retry() }
        }
        .alert(Strings.deleteThreadTitle, isPresented: $confirmingDelete) {
            Button(Strings.delete, role: .destructive, action: delete)
                .accessibilityIdentifier("archived.confirmDelete")
            Button(Strings.cancel, role: .cancel) {}
        } message: {
            Text(Strings.deleteThreadBody)
        }
    }

    private func restore() {
        Task { @MainActor in
            if await model.restore() {
                Haptics.confirm()
                machine.tell(Strings.threadRestored)
                onRestored()
            }
        }
    }

    private func delete() {
        Task { @MainActor in
            if await model.delete() {
                Haptics.reject()
                machine.tell(Strings.threadDeleted)
                onDeleted()
            }
        }
    }
}

/// In the composer's place: it's archived, Restore and Delete.
private struct ArchivedBar: View {
    let busy: Bool
    let connected: Bool
    let onRestore: () -> Void
    let onDelete: () -> Void
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // At accessibility sizes, one compact line over the buttons, so the
        // transcript keeps most of a small screen.
        let large = typeSize.isAccessibilitySize
        VStack(alignment: .leading, spacing: large ? 8 : 10) {
            HStack(spacing: 8) {
                Image(systemName: "archivebox")
                    .foregroundStyle(HalColors.textMuted)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 1) {
                    Text(Strings.archivedThread)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(HalColors.text)
                        .lineLimit(1)
                    if !large {
                        Text(Strings.archivedReadOnly)
                            .font(.caption)
                            .foregroundStyle(HalColors.textFaint)
                    }
                }
            }
            .dynamicTypeSize(...DynamicTypeSize.accessibility1)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("\(Strings.archivedThread). \(Strings.archivedReadOnly)")
            let layout = large ? AnyLayout(VStackLayout(spacing: 8)) : AnyLayout(HStackLayout(spacing: 10))
            layout {
                Button(role: .destructive, action: onDelete) {
                    Label(Strings.delete, systemImage: "trash")
                        .lineLimit(1)
                        .minimumScaleFactor(0.75)
                }
                .buttonStyle(HalSecondaryButtonStyle(tint: HalColors.danger))
                .accessibilityIdentifier("archived.delete")
                Button(action: onRestore) {
                    Label(Strings.restore, systemImage: "arrow.uturn.backward")
                        .lineLimit(1)
                        .minimumScaleFactor(0.75)
                }
                .buttonStyle(.halPrimary)
                .accessibilityIdentifier("archived.restore")
            }
            .dynamicTypeSize(...DynamicTypeSize.accessibility2)
            .disabled(busy || !connected)
        }
        .padding(large ? 10 : 14)
        .background(HalColors.menuBg, in: RoundedRectangle(cornerRadius: HalRadii.sheet))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.sheet).stroke(HalColors.borderStrong))
        .shadow(color: .black.opacity(0.12), radius: 10, y: 3)
        .padding(.horizontal, 14)
        .padding(.bottom, 10)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("archived.bar")
    }
}
