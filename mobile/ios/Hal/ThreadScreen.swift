import Observation
import PhotosUI
import SwiftUI

/// How long after the last keystroke a draft is saved.
let draftSaveDelay: Duration = .milliseconds(250)

/// The most photos one message takes.
let maxPhotos = 6

/// Which of the composer's sheets is open.
enum ComposerSheet: String, Identifiable {
    case model
    case context

    var id: String { rawValue }
}

/// A toast's text, once.
struct Toast: Equatable {
    let seq: Int
    let text: String
}

/// One open thread (Android's `ThreadViewModel`): follows its transcript
/// while the screen is up, and keeps its draft, photos and sheets.
@MainActor
@Observable
final class ThreadModel: TranscriptSource {
    let machine: Machine
    let thread: String
    let transcript: TranscriptState
    let drafts: DraftStore
    private(set) var failures = 0
    /// The composer's text; saved as the thread's draft as it changes.
    var draft = "" {
        didSet { if draft != oldValue { scheduleSave() } }
    }
    /// Shown above the composer: a returned draft may have been sent after all.
    var warning: String?
    var toast: Toast?
    var sheet: ComposerSheet?
    /// The Mac's models for the thread's folder, once read for the model sheet.
    private(set) var models: [ModelInfo]?
    /// Why the models couldn't be read, or a switch the Mac refused: shown in the sheet.
    private(set) var modelError: String?
    /// Another provider's model the user tapped on a started thread: the
    /// sheet asks whether to hand the thread over to it.
    private(set) var handover: ModelInfo?
    /// A handover the Mac hasn't answered yet: its button waits.
    private(set) var handingOver = false
    @ObservationIgnored let attachments: Attachments
    @ObservationIgnored let gallery: GalleryState
    /// The views its code blocks a Mac plugin draws have mounted.
    @ObservationIgnored let fences: FenceHost
    /// Where the transcript's reader is, kept as earlier items come in above.
    @ObservationIgnored let place = HeldPlace()
    /// The turn end the user's own Stop caused (an "error during execution"
    /// that's no failure), once it's in.
    private(set) var stoppedTurnEnd: Int64?
    /// Where the transcript stood when the user tapped Stop: the turn end after it is theirs.
    @ObservationIgnored private var stoppedAt: Int64?
    @ObservationIgnored private var saving: Task<Void, Never>?
    @ObservationIgnored private var loadingModels: Task<Void, Never>?
    @ObservationIgnored private var sheetSeq = 0
    @ObservationIgnored private var closed = false

    init(machine: Machine, thread: String, drafts: DraftStore) {
        self.machine = machine
        self.thread = thread
        self.drafts = drafts
        let transcript = machine.openThread(thread)
        self.transcript = transcript
        gallery = GalleryState { threadImages(transcript.items) }
        fences = FenceHost(machine: machine)
        attachments = Attachments(machine: machine)
        if let saved = drafts.threadDraft(hostId: machine.hostId, threadId: thread) { draft = saved }
        attachments.onError = { [weak self] in self?.say($0) }
        machine.registerDraftReceiver(for: thread) { [weak self] in
            guard let self, !self.closed else { return false }
            self.takeReturned()
            return true
        }
        takeReturned()
    }

    /// A send that didn't go: its text back in the composer.
    func takeReturned() {
        guard let returned = machine.takeDraft(draftKey(thread)) else { return }
        let merged = mergeReturned(draft, returned.text)
        if merged != draft { draft = merged }
        if let warning = returned.warning { self.warning = warning }
        saveDraft()
    }

    func say(_ text: String) {
        guard !text.isEmpty else { return }
        toast = Toast(seq: (toast?.seq ?? 0) + 1, text: text)
    }

    var canSend: Bool { (!draft.isBlank || !attachments.items.isEmpty) && !attachments.uploading }

    func send() {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard canSend else { return }
        let photos = attachments.take()
        draft = ""
        saving?.cancel()
        // Gone from the store now: a send that fails comes back through takeReturned.
        drafts.clearThreadDraft(hostId: machine.hostId, threadId: thread)
        warning = nil
        // The Machine owns it from here: it waits for the connection, and comes
        // back as this thread's draft if it doesn't go. Mid-turn it steers.
        machine.send(thread: thread, text: text, images: photos.compactMap(\.ref), queue: false)
    }

    func stop() {
        let at = transcript.earlier + Int64(transcript.boxes.count)
        call { [self] in
            try await machine.stop(thread: thread)
            // Only a Stop the Mac took: a failed one says nothing about the turn's end.
            stoppedAt = at
            refreshStopped()
        }
    }

    func unqueue(_ id: Int64) { call { [self] in try await machine.unqueue(thread: thread, id: id) } }

    /// A turn that ended "error during execution" right after the user's own
    /// Stop was stopped, not failed: the first turn end at or after the
    /// Stop. Worked out when the Stop lands and as items come (not by each
    /// row, which would read every streamed item).
    func refreshStopped() {
        guard let from = stoppedAt else { return }
        let end = transcript.boxes.lazy.map(\.item).first {
            guard $0.ix >= from, case .turnEnd = $0.body else { return false }
            return true
        }
        guard let end, case .turnEnd(_, let subtype, _, _) = end.body else { return }
        let next: Int64? = subtype == "error_during_execution" ? end.id : nil
        if stoppedTurnEnd != next { stoppedTurnEnd = next }
    }

    func loadEarlier() { machine.loadEarlier(thread) }

    func openModelSheet(cwd: String) {
        modelError = nil
        sheet = .model
        loadModels(cwd: cwd)
    }

    func closeSheet() {
        sheet = nil
        // A handover on its way finishes by itself: its refusal comes as a toast.
        guard !handingOver else { return }
        modelError = nil
        handover = nil
        sheetSeq += 1
    }

    func loadModels(cwd: String) {
        guard loadingModels == nil else { return }
        modelError = nil
        loadingModels = Task { [self] in
            defer { loadingModels = nil }
            do {
                models = try await machine.models(cwd: cwd)
            } catch {
                modelError = clientMessage(error)
            }
        }
    }

    /// A model tapped in the sheet: another provider's on a started thread
    /// asks first (`handover`), any other switches straight away.
    func chooseModel(_ model: ModelInfo, in info: ThreadInfo) {
        if asksFirst(info, model) {
            sheetSeq += 1
            modelError = nil
            handover = model
        } else {
            setModel(model, effort: keptEffort(info, model), account: accountChange(info, model))
        }
    }

    /// Hand the thread over to the model it asked about. The question stays
    /// up until the Mac agrees, and shows its refusal (a busy thread, an older Mac).
    func confirmHandover(in info: ThreadInfo) {
        guard let model = handover, !handingOver else { return }
        handingOver = true
        sheetCall(
            { [self] in
                try await machine.setModel(
                    thread: thread, model: model.value, effort: keptEffort(info, model), handover: true,
                    account: accountChange(info, model))
            },
            done: { [self] ok in
                handingOver = false
                if ok {
                    Haptics.confirm()
                    handover = nil
                } else if sheet != .model {
                    // The model sheet went while it was out (closed, or another
                    // sheet in its place): say why, and forget the question.
                    handover = nil
                    if let why = modelError { say(why) }
                    modelError = nil
                } else if let info = machine.threads[thread] {
                    // Refused: the thread may have changed meanwhile, so the question may no longer apply.
                    threadChanged(info)
                }
            })
    }

    /// Back to the list from the question. Not while the Mac has the
    /// handover: its answer is still to come.
    func cancelHandover() {
        guard !handingOver else { return }
        sheetSeq += 1
        modelError = nil
        handover = nil
    }

    /// The thread changed while the sheet asked: the question goes once it
    /// no longer applies (handed over elsewhere, or a new session not yet started).
    func threadChanged(_ info: ThreadInfo) {
        guard let model = handover, !handingOver, !asksFirst(info, model) else { return }
        cancelHandover()
    }

    func setModel(_ model: ModelInfo, effort: String?, account: String? = nil) {
        sheetCall { [self] in
            try await machine.setModel(thread: thread, model: model.value, effort: effort, account: account)
        }
    }

    func setEffort(_ effort: String) {
        sheetCall { [self] in try await machine.setEffort(thread: thread, effort: effort) }
    }

    /// A change from the model sheet: its refusal shows there, unless a
    /// later change (or closing the sheet) came since. `done` hears whether
    /// it went, but only then too (`seq == sheetSeq`): state it would reset
    /// (`handingOver`) is reset by whatever bumped `sheetSeq` instead
    /// (`closeSheet`, `cancelHandover`, which leave a handover on its way alone).
    private func sheetCall(
        _ action: @escaping @MainActor () async throws -> Void, done: (@MainActor (Bool) -> Void)? = nil
    ) {
        sheetSeq += 1
        let seq = sheetSeq
        modelError = nil
        Task {
            do {
                try await action()
                if seq == sheetSeq { done?(true) }
            } catch {
                failures += 1
                if seq == sheetSeq {
                    modelError = clientMessage(error)
                    done?(false)
                }
            }
        }
    }

    func answerPermission(item: Int64, allow: Bool, remember: Bool) {
        call { [self] in try await machine.answerPermission(thread: thread, item: item, allow: allow, remember: remember) }
    }

    func answerQuestion(item: Int64, answers: [AnswerInfo]) {
        call { [self] in try await machine.answerQuestion(thread: thread, item: item, answers: answers) }
    }

    /// Answer secret request `id` (nil: decline); gives the error, if any.
    func answerSecret(id: String, value: String?) async -> String? {
        do {
            try await machine.answerSecret(thread: thread, id: id, value: value)
            return nil
        } catch {
            failures += 1
            return clientMessage(error)
        }
    }

    /// Why the Mac refused a folder-gone notice's choice, by notice.
    private(set) var folderErrors: [Int64: String] = [:]

    func folderError(item: Int64) -> String? { folderErrors[item] }

    func moveToFolder(item: Int64, folder: String?) {
        // No folder: its own, which makes the worktree again.
        guard let to = folder ?? machine.threads[thread]?.cwd else {
            // Not listed (any more): say so, and the buttons come back.
            failures += 1
            folderErrors[item] = Strings.folderGoneUnlisted
            return
        }
        folderErrors[item] = nil
        Task {
            do {
                try await machine.moveThreadToFolder(thread: thread, folder: to)
            } catch {
                failures += 1
                folderErrors[item] = clientMessage(error)
            }
        }
    }

    private func call(_ action: @escaping @MainActor () async throws -> Void) {
        Task {
            do {
                try await action()
            } catch {
                failures += 1
                say(clientMessage(error))
            }
        }
    }

    private func scheduleSave() {
        saving?.cancel()
        saving = Task { [weak self] in
            try? await Task.sleep(for: draftSaveDelay)
            guard !Task.isCancelled else { return }
            self?.saveDraft()
        }
    }

    func saveDraft() {
        guard !closed else { return }
        drafts.setThreadDraft(hostId: machine.hostId, threadId: thread, text: draft)
    }

    /// The screen went: save the draft now and stop following the thread.
    func close() {
        guard !closed else { return }
        saving?.cancel()
        saveDraft()
        closed = true
        machine.unregisterDraftReceiver(for: thread)
        fences.dispose()
        machine.closeThread(thread)
    }
}

/// A conversation: its transcript, and the composer floating over it
/// (Android's `ThreadScreen`). `onBack` slides it away to the hub, where it
/// stays open.
struct ThreadScreen: View {
    let machine: Machine
    let threadId: String
    let onBack: () -> Void
    /// Archived from its header menu: the screen goes.
    var onArchived: () -> Void = {}

    /// The model lives as long as this screen does (its identity, not its
    /// appearances: a full-screen picture over it makes it "disappear").
    @State private var holder = ScreenModel<ThreadModel>()
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        Group {
            if let model = holder.model {
                ThreadContent(model: model, onBack: onBack, onArchived: onArchived)
            } else {
                HalColors.appBg
            }
        }
        .onAppear {
            if holder.model == nil {
                holder.set(ThreadModel(machine: machine, thread: threadId, drafts: .shared)) { $0.close() }
            }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase != .active { holder.model?.saveDraft() }
        }
    }
}

/// A screen's model, made once it first shows and closed (`onGone`) when
/// the screen is gone for good: when SwiftUI lets go of the screen's state.
@MainActor
@Observable
final class ScreenModel<Model: AnyObject> {
    private(set) var model: Model?
    /// Closes the model; read from `deinit`, which isn't on the main actor
    /// (it only hands it back to the main actor).
    @ObservationIgnored nonisolated(unsafe) private var close: UncheckedSend<() -> Void>?

    func set(_ model: Model, onGone: @escaping (Model) -> Void) {
        self.model = model
        close = UncheckedSend { onGone(model) }
    }

    deinit {
        guard let close else { return }
        Task { @MainActor in close.value() }
    }
}

/// Hands main-actor objects to a main-actor task from a nonisolated deinit.
struct UncheckedSend<T>: @unchecked Sendable {
    let value: T
    init(_ value: T) { self.value = value }
}

/// The screen around the transcript. It reads nothing that changes with
/// other threads: the views that show this thread's info read it
/// themselves, so another thread streaming doesn't redraw this one.
private struct ThreadContent: View {
    let model: ThreadModel
    let onBack: () -> Void
    let onArchived: () -> Void

    @State private var picked: [PhotosPickerItem] = []
    @State private var picking = false
    @State private var archiveRequest: ArchiveRequest?
    /// The transcript's height, for the secret cards' share of it.
    @State private var paneHeight: CGFloat = 600
    /// The conversation's plugin panels, from the navigation (stage 4).
    @Environment(\.panelsToggle) private var panels

    var body: some View {
        @Bindable var model = model
        @Bindable var gallery = model.gallery
        let machine = model.machine
        NavigationStack {
            VStack(spacing: 0) {
                TranscriptPane(model: model)
                    .safeAreaInset(edge: .bottom, spacing: 0) {
                        VStack(spacing: 8) {
                            if let toast = model.toast { ToastView(toast: toast) { model.toast = nil } }
                            SecretCards(model: model, height: paneHeight)
                            Composer(model: model, onAttach: { picking = true })
                        }
                        .padding(.top, 8)
                        .background {
                            // Scrolled transcript lines fade cleanly above the composer, and solid
                            // `canvasBottom` fills everything behind and below it to the physical
                            // screen edge (or keyboard edge).
                            VStack(spacing: 0) {
                                LinearGradient(
                                    colors: [HalColors.canvasBottom.opacity(0), HalColors.canvasBottom],
                                    startPoint: .top, endPoint: .bottom
                                )
                                .frame(height: 28)
                                HalColors.canvasBottom
                                    .frame(maxHeight: .infinity)
                            }
                            .ignoresSafeArea(.container, edges: .bottom)
                            .allowsHitTesting(false)
                        }
                    }
                    // Measured outside the inset the cards are in, so their
                    // own height doesn't feed back into it.
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { paneHeight = $0 }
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
                ToolbarItem(placement: .principal) { TitleView(machine: machine, threadId: model.thread) }
                if panels.available {
                    ToolbarItem(placement: .topBarTrailing) { PanelsButton(toggle: panels) }
                }
                if machine.supportsArchive {
                    ToolbarItem(placement: .topBarTrailing) {
                        Menu {
                            Button {
                                let info = machine.threads[model.thread]
                                archiveRequest = ArchiveRequest(
                                    thread: model.thread, title: info?.title, project: info?.project)
                            } label: {
                                Label(Strings.archive, systemImage: "archivebox")
                            }
                            .accessibilityIdentifier("thread.archive")
                        } label: {
                            Image(systemName: "ellipsis.circle")
                                .foregroundStyle(HalColors.textMuted)
                        }
                        .accessibilityLabel(Strings.threadMenu)
                        .accessibilityIdentifier("thread.menu")
                    }
                }
            }
        }
        .archiveAction(machine: machine, request: $archiveRequest) { _ in onArchived() }
        .fullOutputSheet(model.transcript)
        .environment(\.halMachine, machine)
        // An object, not a closure: it stays equal, so nothing reading it redraws for it.
        .environment(gallery)
        .environment(\.fenceHost, model.fences)
        .environment(\.openURL, OpenURLAction { gallery.openLink($0, web: machine.openLink) })
        .vectorViewer(Binding(get: { model.fences.expanded }, set: { model.fences.expanded = $0 }))
        .fullScreenCover(isPresented: $gallery.isOpen) {
            ImageViewer(gallery: gallery).environment(\.halMachine, machine)
        }
        .sheet(item: $model.sheet, onDismiss: model.closeSheet) { sheet in
            ComposerSheetView(model: model, sheet: sheet)
        }
        .photosPicker(
            isPresented: $picking, selection: $picked, maxSelectionCount: maxPhotos, matching: .images,
            photoLibrary: .shared()
        )
        .onChange(of: picked) { _, items in
            guard !items.isEmpty else { return }
            model.attachments.add(items)
            picked = []
        }
        .onChange(of: machine.returnedSeq) { _, _ in model.takeReturned() }
    }
}

/// A composer sheet, reading the thread itself.
private struct ComposerSheetView: View {
    let model: ThreadModel
    let sheet: ComposerSheet

    var body: some View {
        if let thread = model.machine.threads[model.thread] {
            switch sheet {
            case .model:
                ModelSheet(
                    selected: { isCurrentModel(thread, $0) }, modelName: thread.modelName,
                    effortLevels: thread.effortLevels, effort: thread.effort, models: model.models,
                    error: model.modelError, onRetry: { model.loadModels(cwd: thread.cwd) },
                    onModel: { model.chooseModel($0, in: thread) },
                    onEffort: model.setEffort,
                    handover: model.handover.map { target in
                        HandoverQuestion(
                            to: target, move: movesAccount(thread, target), running: thread.running,
                            busy: model.handingOver,
                            onConfirm: { model.confirmHandover(in: thread) }, onCancel: model.cancelHandover)
                    }
                )
                .environment(\.halMachine, model.machine)
                .onChange(of: thread.provider) { _, _ in model.threadChanged(thread) }
                .onChange(of: thread.started) { _, _ in model.threadChanged(thread) }
                .onChange(of: thread.account) { _, _ in model.threadChanged(thread) }
            case .context:
                if let context = thread.context { ContextSheet(context: context) }
            }
        }
    }
}

/// Reads whether the thread runs (which changes with any thread on the Mac)
/// and hands the list just that: the list redraws only when it changes.
private struct TranscriptPane: View {
    let model: ThreadModel

    var body: some View {
        TranscriptList(model: model, running: model.machine.threads[model.thread]?.running == true)
    }
}

private let transcriptSpace = "transcript"
private let bottomId = "bottom"
private let earlierId = "earlier"

/// The transcript: oldest at the top, opening at its end. It follows what
/// comes while it's at the end (and the reader isn't scrolling), reads
/// further back once it settles near its top, and keeps the reader's place
/// when earlier items come in above.
struct TranscriptList: View {
    let model: any TranscriptSource
    let running: Bool
    /// Offered when it couldn't be opened (an archived thread read again).
    var onRetry: (() -> Void)?

    /// The end of the list is on screen.
    @State private var atBottom = true
    /// The reader's finger (or a fling) is moving the list.
    @State private var scrolling = false
    /// Only ever moved to put the reader back after earlier items came in.
    @State private var position = ScrollPosition()
    @State private var viewport: CGFloat = 0
    /// The dot that reads further back is within a screen of the top.
    @State private var earlierInReach = false
    /// The question whose reply was scrolled into view, and whether to follow
    /// new items still (until the reader scrolls): answering it goes on below.
    @State private var revealed: Int64?
    @State private var following = false
    /// The list has appeared once: appearing again (after the picture viewer
    /// closes, say) leaves the reader where they were.
    @State private var opened = false

    /// The newest item changed, or became a question: follow it to the end,
    /// or show the top of the reply above a question waiting, which a card
    /// taller than the screen would hide (#593).
    private func newest(_ proxy: ScrollViewProxy, opening: Bool = false) {
        guard !scrolling else { return }
        let question = pendingQuestionReply(model.transcript.rows)
        // Its first rows: the list opens at its end, but may not have settled there yet.
        let atBottom = atBottom || opening
        switch followAction(atBottom: atBottom, following: following, revealed: revealed, question: question) {
        case .stay:
            break
        case .end:
            following = false
            proxy.scrollTo(bottomId, anchor: .bottom)
        case .reveal:
            guard let question else { return }
            revealed = question.question
            following = true
            proxy.scrollTo(bottomId, anchor: .bottom)
            Task { @MainActor in
                // Once the list has laid its end out; not if the reader took over meanwhile.
                try? await Task.sleep(for: .milliseconds(200))
                guard following, !scrolling else { return }
                proxy.scrollTo(question.reply, anchor: .top)
            }
        }
    }

    var body: some View {
        let transcript = model.transcript
        if let error = transcript.error, transcript.boxes.isEmpty {
            EmptyState(title: Strings.threadCantOpen, message: error, onRetry: onRetry)
        } else if !transcript.loaded {
            PulsingDot(size: 10, color: HalColors.textFaint, label: Strings.loading)
                .frame(width: 10, height: 10)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if transcript.boxes.isEmpty {
            EmptyState(title: Strings.threadEmpty)
        } else {
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(spacing: 0) {
                        if transcript.earlier > 0 {
                            PulsingDot(size: 8, color: HalColors.textFaint, label: Strings.loading)
                                .frame(width: 8, height: 8)
                                .frame(maxWidth: .infinity)
                                .padding(16)
                                .id(earlierId)
                                .accessibilityIdentifier("thread.earlier")
                                // Within a screen of the top: read further back. A batch in
                                // above the kept row puts it far off again, so batches don't
                                // chain; scrolling up to it again reads the next.
                                .onGeometryChange(for: Bool.self) { geometry in
                                    geometry.frame(in: .named(transcriptSpace)).maxY > -viewport
                                } action: { earlierInReach = $0 }
                                // Only once the list rests there: opening lays it out from
                                // its top for a moment before it settles at its end, and a
                                // fling past the top reads on once it stops.
                                .task(id: earlierInReach && !scrolling) {
                                    guard earlierInReach && !scrolling else { return }
                                    try? await Task.sleep(for: .milliseconds(300))
                                    if !Task.isCancelled && earlierInReach && !scrolling { loadEarlier() }
                                }
                        }
                        ForEach(transcript.rows) { row in
                            switch row {
                            case .item(let box, let inLastTurn):
                                TranscriptItemView(box: box, actions: model, inRunningTurn: running && inLastTurn)
                            case .header(let header):
                                ToolGroupHeaderView(header: header, running: running) {
                                    transcript.toggleGroup(header.firstId, folded: header.folded)
                                }
                            }
                        }
                        if running { WorkingRow() }
                        Color.clear
                            .frame(height: 1)
                            .id(bottomId)
                            // Measured against the screen: a lazy list keeps rows "appeared"
                            // well past its edge.
                            .onGeometryChange(for: Bool.self) { geometry in
                                geometry.frame(in: .named(transcriptSpace)).minY <= viewport + 8
                            } action: { atBottom = $0 }
                            .onDisappear { atBottom = false }
                        if let last = transcript.boxes.last {
                            FollowLast(box: last, follow: atBottom && !scrolling) {
                                proxy.scrollTo(bottomId, anchor: .bottom)
                            }
                        }
                    }
                    .padding(.top, 8)
                    .padding(.bottom, 8)
                }
                .coordinateSpace(.named(transcriptSpace))
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { viewport = $0 }
                // Opens at the end; a reply growing doesn't move the list (FollowLast
                // follows it while at the end); following pauses while the reader scrolls.
                .defaultScrollAnchor(.bottom, for: .initialOffset)
                .defaultScrollAnchor(.top, for: .sizeChanges)
                .scrollPosition($position)
                // Earlier items came in above (only while the list rests: see
                // `TranscriptState.holding`): it moves down by what they added, so the
                // rows on screen stay where they were.
                .onScrollGeometryChange(for: HeldPlace.Metrics.self) { geometry in
                    HeldPlace.Metrics(
                        y: geometry.contentOffset.y + geometry.contentInsets.top, height: geometry.contentSize.height)
                } action: { _, now in
                    if let y = model.place.update(now, earlier: transcript.earlier) {
                        position.scrollTo(y: y)
                        transcript.prependSettled()
                    }
                }
                // A batch that added no height the list sees (calls joining a folded
                // group) isn't waited for: a later change isn't its.
                .task(id: transcript.earlier) {
                    try? await Task.sleep(for: .seconds(1))
                    guard !Task.isCancelled else { return }
                    model.place.settle(earlier: transcript.earlier)
                    transcript.prependSettled()
                }
                // The keyboard came up: less of the list shows, from the bottom. A list
                // at its end scrolls to keep its end in view, so the next turn is
                // followed (#387); `.sizeChanges` keeps the top, for a reply growing.
                .onScrollGeometryChange(for: EndInView.self) { geometry in
                    EndInView(geometry)
                } action: { old, new in
                    if new.shown < old.shown && old.atEnd && !scrolling {
                        proxy.scrollTo(bottomId, anchor: .bottom)
                    }
                }
                .onScrollPhaseChange { _, phase in
                    if phase == .interacting { following = false }
                    scrolling = phase.isScrolling
                    transcript.holding = phase.isScrolling
                }
                .onDisappear {
                    transcript.holding = false
                    model.place.settle(earlier: transcript.earlier)
                    transcript.prependSettled()
                }
                .scrollDismissesKeyboard(.interactively)
                .accessibilityIdentifier("thread.transcript")
                // A new item (not a reply growing): follow it if at the end.
                .onChange(of: transcript.rows.last?.id) { old, _ in
                    model.refreshStopped()
                    newest(proxy, opening: old == nil)
                }
                // Opened with a question waiting: show its reply once the list is at its end.
                .task {
                    guard !opened else { return }
                    opened = true
                    try? await Task.sleep(for: .milliseconds(200))
                    if !Task.isCancelled { newest(proxy, opening: true) }
                }
                // A call's questions come in after the call does.
                .background {
                    if let last = transcript.boxes.last {
                        QuestionArrives(box: last) { newest(proxy) }
                    }
                }
                .overlay(alignment: .bottomTrailing) {
                    if !atBottom {
                        Button {
                            Haptics.click()
                            // A lazy list knows its ForEach rows' ids before it builds
                            // them, not the end marker's: the last row first, then the
                            // very end once it's there.
                            if let last = transcript.rows.last?.id { proxy.scrollTo(last, anchor: .bottom) }
                            Task { @MainActor in
                                for _ in 0..<10 where !atBottom {
                                    try? await Task.sleep(for: .milliseconds(80))
                                    proxy.scrollTo(bottomId, anchor: .bottom)
                                }
                            }
                        } label: {
                            Image(systemName: "chevron.down")
                                .font(.body.weight(.semibold))
                                .foregroundStyle(HalColors.text)
                                .frame(width: 44, height: 44)
                                .background(HalColors.menuBg, in: Circle())
                                .overlay(Circle().stroke(HalColors.borderStrong))
                                .shadow(color: .black.opacity(0.15), radius: 4, y: 2)
                        }
                        .accessibilityLabel(Strings.scrollToEnd)
                        .accessibilityIdentifier("thread.toBottom")
                        .padding(.trailing, 16)
                        .padding(.bottom, 12)
                        .transition(.scale.combined(with: .opacity))
                    }
                }
                .animation(.easeOut(duration: 0.15), value: atBottom)
            }
        }
    }

    private func loadEarlier() {
        let transcript = model.transcript
        guard transcript.earlier > 0, !transcript.loadingEarlier else { return }
        model.loadEarlier()
    }
}

/// How tall the part of the list that shows is (between the bars, the
/// composer and the keyboard), and whether its end is in it.
private struct EndInView: Equatable {
    var shown: CGFloat
    var atEnd: Bool

    init(_ geometry: ScrollGeometry) {
        shown = geometry.containerSize.height
        // The offset counts from under the top bar (it's -insets.top at the top),
        // and the container's height leaves out the bars, composer and keyboard.
        let shownTo = geometry.contentOffset.y + geometry.contentInsets.top + shown
        atEnd = shownTo >= geometry.contentSize.height - 24
    }
}

/// Where the transcript's reader is, to keep them there when earlier items
/// come in above. Not observed: it changes as the list scrolls, and nothing
/// draws it.
final class HeldPlace {
    struct Metrics: Equatable {
        /// The top of what's on screen, from the top of the content.
        var y: CGFloat
        var height: CGFloat
    }

    private var last: Metrics?
    private var earlier: Int64 = 0

    /// The list is now at `now` with `earlier` items before it: where to
    /// scroll, if items came in above since it was last seen.
    func update(_ now: Metrics, earlier: Int64) -> CGFloat? {
        defer { last = now }
        guard let last, earlier < self.earlier else {
            self.earlier = earlier
            return nil
        }
        // Not laid out with them yet: the next change is.
        guard now.height != last.height else { return nil }
        self.earlier = earlier
        return last.y + now.height - last.height
    }

    /// No change since `earlier` items came in is theirs any more.
    func settle(earlier: Int64) {
        self.earlier = earlier
    }
}

/// Keeps the list at its end while the newest item grows (a reply
/// streaming), if it was there: only this redraws as it does.
private struct FollowLast: View {
    let box: ItemBox
    let follow: Bool
    let scroll: () -> Void

    var body: some View {
        Color.clear
            .frame(height: 0)
            .onChange(of: box.item) { _, _ in
                if follow { scroll() }
            }
            .accessibilityHidden(true)
    }
}

/// Calls `changed` when the last item turns into a question (its questions
/// come in after the call does). Its own view, so the list doesn't redraw as
/// the last item streams.
private struct QuestionArrives: View {
    let box: ItemBox
    let changed: () -> Void

    var body: some View {
        let asks = if case .tool(let tool) = box.item.body { !tool.questions.isEmpty } else { false }
        Color.clear
            .frame(width: 0, height: 0)
            .onChange(of: asks) { _, now in
                if now { changed() }
            }
            .accessibilityHidden(true)
    }
}

/// Shows or hides the conversation's plugin panels; a dot while it has
/// some and they're hidden.
private struct PanelsButton: View {
    let toggle: PanelsToggle

    var body: some View {
        Button {
            Haptics.click()
            toggle.toggle()
        } label: {
            Image(systemName: "sidebar.right")
                .foregroundStyle(toggle.open ? HalColors.accent : HalColors.textMuted)
                .overlay(alignment: .topTrailing) {
                    if !toggle.open {
                        Circle()
                            .fill(HalColors.accent)
                            .frame(width: 6.5, height: 6.5)
                            .offset(x: 2, y: -2)
                    }
                }
        }
        .accessibilityLabel(toggle.open ? PluginStrings.closePanels : PluginStrings.openPanels)
        .accessibilityIdentifier("thread.panels")
    }
}

private struct TitleView: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    let machine: Machine
    let threadId: String

    var body: some View {
        let thread = machine.threads[threadId]
        let running = thread?.running == true
        VStack(spacing: 0) {
            HStack(spacing: 6) {
                Text(thread?.title ?? Strings.untitledThread)
                    .font(.headline)
                    .foregroundStyle(HalColors.text)
                    .lineLimit(1)
                if thread?.background == true {
                    Image(systemName: "bell.slash")
                        .font(.caption)
                        .foregroundStyle(HalColors.textFaint)
                        .accessibilityLabel(Strings.backgroundThread)
                }
            }
            HStack(spacing: 5) {
                if let branch = thread?.branch, !branch.isEmpty {
                    HStack(spacing: 4) {
                        WorktreeIcon(status: thread?.worktreeStatus)
                            .font(.caption2)
                            .imageScale(.small)
                        Text(branch)
                            .font(.code(11, typeSize))
                            .foregroundStyle(HalColors.textFaint)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                    .accessibilityElement(children: .combine)
                    Text("·").font(.caption2).foregroundStyle(HalColors.textFaint)
                        .accessibilityHidden(true)
                }
                state(thread, running: running)
                    .font(.caption2.weight(.medium))
                    .accessibilityIdentifier("thread.state")
            }
        }
    }
}

extension TitleView {
    /// Working or idle, or, when idle, what its subthreads are doing.
    @ViewBuilder fileprivate func state(_ thread: ThreadInfo?, running: Bool) -> some View {
        let subthreads =
            running || thread?.needsInput == true
            ? SubthreadRollup.none : subthreadRollup(for: threadId, in: machine.threads)
        // The longer subthread texts share the width with the branch, each
        // truncating; the short `Idle` and `Working` keep theirs.
        if subthreads.needsInput > 0 {
            HStack(spacing: 4) {
                Image(systemName: subthreads.pendingQuestion ? "questionmark.circle" : "checkmark.shield")
                    .font(.system(size: 11))
                    .accessibilityHidden(true)
                Text(Strings.hubSubthreadWaiting).lineLimit(1).truncationMode(.tail)
            }
            .foregroundStyle(HalColors.warning)
            .accessibilityElement(children: .combine)
        } else if subthreads.working > 0 {
            HStack(spacing: 4) {
                NestedRing(color: HalColors.info, size: 11).accessibilityHidden(true)
                Text(Strings.subthreadsWorking(subthreads.working)).lineLimit(1).truncationMode(.tail)
            }
            .foregroundStyle(HalColors.info)
            .accessibilityElement(children: .combine)
        } else {
            Text(running ? Strings.threadRunning : Strings.threadIdle)
                .foregroundStyle(running ? HalColors.accent : HalColors.textFaint)
                .lineLimit(1)
                .layoutPriority(1)
        }
    }
}

private struct WorkingRow: View {
    var body: some View {
        HStack(spacing: 10) {
            PulsingDot(size: 9, color: HalColors.accent).frame(width: 9, height: 9)
            Text(Strings.threadWorking).font(.subheadline.weight(.medium)).foregroundStyle(HalColors.textMuted)
            Spacer()
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 10)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("thread.working")
    }
}

/// A line of news over the composer that goes by itself.
struct ToastView: View {
    let toast: Toast
    let onGone: () -> Void

    var body: some View {
        Text(toast.text)
            .font(.callout)
            .foregroundStyle(HalColors.appBg)
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .background(HalColors.text.opacity(0.9), in: RoundedRectangle(cornerRadius: HalRadii.menu))
            .padding(.horizontal, 16)
            .transition(.opacity)
            .accessibilityIdentifier("toast")
            .task(id: toast.seq) {
                try? await Task.sleep(for: .seconds(4))
                if !Task.isCancelled { onGone() }
            }
    }
}

/// The secrets the thread's agent asked for, above the composer; many or
/// long ones scroll. `height`: the transcript's, which the keyboard
/// shrinks: the cards take at most a part of it, so they never reach the
/// navigation bar.
private struct SecretCards: View {
    let model: ThreadModel
    let height: CGFloat

    var body: some View {
        let requests = model.machine.threads[model.thread]?.secretRequests ?? []
        if !requests.isEmpty {
            ScrollView {
                VStack(spacing: 8) {
                    ForEach(requests, id: \.id) { request in
                        SecretCard(request: request) { value in
                            await model.answerSecret(id: request.id, value: value)
                        }
                    }
                }
            }
            .scrollBounceBehavior(.basedOnSize)
            // Room for the navigation bar, the composer and a little of the
            // transcript: the whole card at rest, and a scrolling part of it
            // with the keyboard up.
            .frame(maxHeight: min(400, max(132, height - 260)))
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, 14)
        }
    }
}

/// The composer card, as the desktop's: the text above one quiet toolbar
/// with Attach, the model to switch, the context ring, Stop while running
/// and the sand Send. What's on its way (and any warning) floats above it.
private struct Composer: View {
    let model: ThreadModel
    let onAttach: () -> Void
    @FocusState private var focused: Bool

    var body: some View {
        @Bindable var model = model
        let machine = model.machine
        let thread = machine.threads[model.thread]
        let running = thread?.running == true
        let outbox = thread?.outbox ?? []
        let waiting = machine.connection.isConnected ? [] : machine.pending.filter { $0.thread == model.thread }
        VStack(spacing: 8) {
            if model.warning != nil || !outbox.isEmpty || !waiting.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    if let warning = model.warning {
                        Text(warning).font(.footnote).foregroundStyle(HalColors.danger).padding(.horizontal, 4)
                    }
                    // In the Mac's outbox: steering mid-turn, or queued for after it
                    // (with no turn running, the provider still starting, say, it just
                    // waits to be sent).
                    ForEach(outbox, id: \.id) { item in
                        let queued = item.state == .queued
                        let subtitle =
                            !queued ? Strings.outboxSteering : running ? Strings.outboxQueued : Strings.outboxQueuedIdle
                        PendingRow(
                            text: outboxPreview(item), subtitle: subtitle,
                            icon: queued ? "clock" : "arrow.up",
                            onCancel: queued
                                ? {
                                    Haptics.click()
                                    model.unqueue(item.id)
                                } : nil)
                    }
                    // Held locally or waiting for an acknowledgement after a drop.
                    ForEach(waiting) { item in
                        let cancellable = machine.canCancel(item)
                        PendingRow(
                            text: item.text.isEmpty ? "📷" : item.text,
                            subtitle: cancellable ? Strings.waitingToSend : Strings.pendingSending,
                            icon: cancellable ? "clock" : "arrow.up",
                            onCancel: cancellable
                                ? {
                                    Haptics.click()
                                    machine.cancel(item)
                                } : nil)
                    }
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(HalColors.menuBg, in: RoundedRectangle(cornerRadius: HalRadii.menu))
                .overlay(RoundedRectangle(cornerRadius: HalRadii.menu).stroke(HalColors.borderStrong))
                .shadow(color: .black.opacity(0.08), radius: 6, y: 2)
                .accessibilityIdentifier("composer.outbox")
            }
            VStack(alignment: .leading, spacing: 0) {
                if !model.attachments.items.isEmpty {
                    AttachmentRow(attachments: model.attachments)
                        .padding(.leading, 16)
                        .padding(.trailing, 14)
                        .padding(.bottom, 8)
                }
                TextField(running ? Strings.composerSteer : Strings.composerMessage, text: $model.draft, axis: .vertical)
                    .lineLimit(1...6)
                    .font(.body)
                    .foregroundStyle(HalColors.text)
                    .tint(HalColors.accent)
                    .focused($focused)
                    .textInputAutocapitalization(.sentences)
                    .padding(.leading, 16)
                    .padding(.trailing, 14)
                    .padding(.bottom, 4)
                    .frame(minHeight: 28)
                    .accessibilityIdentifier("composer.text")
                HStack(spacing: 2) {
                    Button(action: onAttach) {
                        Image(systemName: "photo.badge.plus")
                            .font(.system(size: 17))
                            .foregroundStyle(HalColors.textMuted)
                            .frame(width: 44, height: 44)
                            .contentShape(Rectangle())
                    }
                    .accessibilityLabel(Strings.attachPhotos)
                    .accessibilityIdentifier("composer.attach")
                    Group {
                        if let thread {
                            ModelChip(name: thread.modelName, effort: thread.effort, account: thread.account) {
                                Haptics.click()
                                model.openModelSheet(cwd: thread.cwd)
                            }
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    if let context = thread?.context {
                        ContextRing(context: context) {
                            Haptics.click()
                            model.sheet = .context
                        }
                    }
                    if running {
                        RoundButton(
                            icon: "stop.fill", iconSize: 13, fill: HalColors.surfaceHover, tint: HalColors.text,
                            border: HalColors.borderStrong, label: Strings.stop, id: "composer.stop"
                        ) {
                            Haptics.reject()
                            model.stop()
                        }
                    }
                    let canSend = model.canSend
                    RoundButton(
                        icon: "arrow.up", iconSize: 15, fill: canSend ? HalColors.accent : HalColors.surfaceHover,
                        tint: canSend ? HalColors.onAccent : HalColors.textFaint, border: nil, label: Strings.send,
                        id: "composer.send"
                    ) {
                        Haptics.confirm()
                        model.send()
                    }
                    .disabled(!canSend)
                }
                .padding(.leading, 6)
                .padding(.trailing, 8)
            }
            .padding(.top, 12)
            .padding(.bottom, 6)
            .background(HalColors.menuBg, in: RoundedRectangle(cornerRadius: HalRadii.sheet))
            .overlay(
                RoundedRectangle(cornerRadius: HalRadii.sheet)
                    .stroke(focused ? HalColors.accent.opacity(0.6) : HalColors.borderStrong)
            )
            .shadow(color: .black.opacity(0.12), radius: 10, y: 3)
        }
        .padding(.horizontal, 14)
        .padding(.bottom, 10)
        // A breakdown with nothing to break down (a new session hasn't reported) closes.
        .onChange(of: thread?.context == nil) { _, gone in
            if gone && model.sheet == .context { model.closeSheet() }
        }
    }

    private func outboxPreview(_ item: OutgoingMessage) -> String {
        let lines = item.text.split(separator: "\n", omittingEmptySubsequences: false)
        let first = (lines.first { !String($0).isBlank } ?? lines.first ?? "").trimmingCharacters(in: .whitespaces)
        let base = first.isEmpty ? "📷" : first
        let withSender = item.sender.flatMap { $0.isBlank ? nil : Strings.outboxFrom($0, base) } ?? base
        return item.attachments > 0 ? Strings.outboxImages(withSender, Int(item.attachments)) : withSender
    }
}

/// A circle button in the composer's toolbar (Send, Stop, Start).
struct RoundButton: View {
    let icon: String?
    let iconSize: CGFloat
    let fill: Color
    let tint: Color
    let border: Color?
    let label: String
    let id: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            ZStack {
                Circle().fill(fill)
                if let border { Circle().stroke(border) }
                if let icon {
                    Image(systemName: icon)
                        .font(.system(size: iconSize, weight: .bold))
                        .foregroundStyle(tint)
                }
            }
            .frame(width: 32, height: 32)
            .frame(width: 44, height: 44)
            .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
        .accessibilityIdentifier(id)
    }
}

/// A message on its way, above the composer: its first line, what's
/// happening to it, and Cancel while it can be taken back.
private struct PendingRow: View {
    let text: String
    let subtitle: String
    let icon: String
    let onCancel: (() -> Void)?

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: icon).font(.system(size: 13)).foregroundStyle(HalColors.textFaint).frame(width: 18)
            VStack(alignment: .leading, spacing: 1) {
                Text(text).font(.callout).foregroundStyle(HalColors.text).lineLimit(1)
                Text(subtitle).font(.caption2).foregroundStyle(HalColors.textFaint).lineLimit(1)
            }
            Spacer(minLength: 0)
            if let onCancel {
                Button(action: onCancel) {
                    Image(systemName: "xmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(HalColors.textMuted)
                        .frame(width: 44, height: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(Strings.cancel)
                .accessibilityIdentifier("outbox.cancel")
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("outbox.row")
    }
}
