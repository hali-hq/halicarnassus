import Observation
import PhotosUI
import SwiftUI

/// Which of the new thread's sheets is open.
enum NewThreadSheet: String, Identifiable {
    case model
    case mode

    var id: String { rawValue }
}

/// A new thread in `project` (Android's `NewThreadViewModel`), starting with
/// the model, effort, mode and worktree the last one used, or with what
/// draft `draftId` saved. The prompt and those choices are saved as the
/// draft while there's text, so it outlives the screen and the app.
@MainActor
@Observable
final class NewThreadModel {
    let machine: Machine
    let project: String
    let draftId: String
    var prompt = "" {
        didSet { if prompt != oldValue { scheduleSave() } }
    }
    private(set) var useWorktree: Bool
    private(set) var models: [ModelInfo]?
    private(set) var model: ModelInfo?
    private(set) var effort: String?
    private(set) var mode: PermissionMode
    private(set) var starting = false
    /// Why the models couldn't be read (the user can retry, or it retries on reconnect).
    private(set) var modelsError: String?
    var sheet: NewThreadSheet?
    var toast: Toast?
    /// The started thread's id, for the screen to open.
    private(set) var started: String?
    @ObservationIgnored let attachments: Attachments
    @ObservationIgnored private let prefs: NewThreadPrefs
    @ObservationIgnored private let drafts: DraftStore
    /// The model and effort the user last asked for; `model` and `effort` are what's offered of them.
    @ObservationIgnored private var wantedModel: String?
    @ObservationIgnored private var wantedEffort: String?
    @ObservationIgnored private var loading: Task<Void, Never>?
    @ObservationIgnored private var saving: Task<Void, Never>?
    /// Started: the draft is the thread now, so nothing saves it again.
    @ObservationIgnored private var startedOk = false

    init(
        machine: Machine, project: String, draftId: String, prefs: NewThreadPrefs, drafts: DraftStore
    ) {
        self.machine = machine
        self.project = project
        self.draftId = draftId
        self.prefs = prefs
        self.drafts = drafts
        let saved = drafts.newThreadDraft(draftId)
        useWorktree = saved?.newWorktree ?? prefs.newWorktree
        wantedModel = saved?.model ?? prefs.model
        wantedEffort = saved?.effort ?? prefs.effort
        // A mode this version doesn't know: the last one used, as Android.
        mode = saved?.mode.flatMap { m in allPermissionModes.first { permissionModeName($0) == m } } ?? prefs.mode
        prompt = saved?.text ?? ""
        attachments = Attachments(machine: machine)
        attachments.onError = { [weak self] in self?.say($0) }
        // A start that failed while no screen showed this draft: its prompt, kept with what's here.
        if let returned = machine.takeDraft(newThreadDraftKey(draftId)) {
            prompt = mergeReturned(prompt, returned.text)
        }
        loadModels()
    }

    func say(_ text: String) {
        guard !text.isEmpty else { return }
        toast = Toast(seq: (toast?.seq ?? 0) + 1, text: text)
    }

    func loadModels() {
        guard loading == nil, models == nil else { return }
        modelsError = nil
        loading = Task { [self] in
            defer { loading = nil }
            do {
                let list = try await machine.models(cwd: project)
                models = list
                model = pickModel(list, wanted: wantedModel)
                effort = pickEffort(model, wanted: wantedEffort)
                mode = modeAllowed(mode, for: model)
            } catch {
                modelsError = clientMessage(error)
            }
        }
    }

    func chooseModel(_ choice: ModelInfo) {
        model = choice
        wantedModel = choice.value
        effort = pickEffort(choice, wanted: wantedEffort)
        // A provider that runs only some modes (Pi: Full access) switches to its first.
        mode = modeAllowed(mode, for: choice)
        prefs.model = choice.value
        saveDraft()
    }

    func chooseEffort(_ level: String) {
        wantedEffort = level
        effort = level
        prefs.effort = level
        saveDraft()
    }

    func chooseMode(_ choice: PermissionMode) {
        mode = choice
        prefs.mode = choice
        saveDraft()
    }

    func chooseWorktree(_ on: Bool) {
        useWorktree = on
        prefs.newWorktree = on
        saveDraft()
    }

    /// Nothing typed or attached: closing it loses nothing.
    var isEmpty: Bool { prompt.isBlank && attachments.items.isEmpty && !starting }

    var canStart: Bool { !starting && !prompt.isBlank && !attachments.uploading }

    private func scheduleSave() {
        saving?.cancel()
        saving = Task { [weak self] in
            try? await Task.sleep(for: draftSaveDelay)
            guard !Task.isCancelled else { return }
            self?.saveDraft()
        }
    }

    func saveDraft(revive: Bool = false) {
        guard !startedOk, !starting || revive else { return }
        drafts.setNewThreadDraft(
            NewThreadDraft(
                id: draftId, hostId: machine.hostId, project: project, text: prompt, model: wantedModel,
                effort: wantedEffort, mode: permissionModeName(mode), newWorktree: useWorktree,
                updatedAt: nowMillis()),
            revive: revive)
    }

    /// Throw the draft away.
    func discard() {
        saving?.cancel()
        startedOk = true
        drafts.deleteNewThreadDraft(draftId)
        prompt = ""
    }

    func start(isGit: Bool) {
        guard canStart else { return }
        // Saved as it is now, so a start that fails comes back as this draft
        // even if this screen is gone by then.
        saving?.cancel()
        saveDraft()
        starting = true
        Task { [self] in
            defer { starting = false }
            // A fast Start while the models are still coming would go without
            // the remembered model and effort: wait for them, while connected
            // (offline, the start waits in the Machine, listed with Cancel).
            if machine.connection.isConnected, let loading {
                await waitAtMost(.seconds(10)) { await loading.value }
            }
            // What this thread starts with is what the next one will.
            if let model { prefs.model = model.value }
            if let effort { prefs.effort = effort }
            prefs.mode = mode
            // The "No project" group: the Mac makes the chat's folder; never a worktree.
            let projectless = isProjectlessKey(project)
            let git = isGit && !projectless
            if git { prefs.newWorktree = useWorktree }
            let options = NewThreadOptions(
                cwd: project, prompt: prompt.trimmingCharacters(in: .whitespacesAndNewlines),
                images: attachments.refs, worktree: nil, newWorktree: git && useWorktree, model: model?.value,
                effort: effort, mode: mode, op: "", projectless: projectless, account: model?.account?.id)
            // It's a thread now (or held by the Machine): no longer a draft.
            drafts.deleteNewThreadDraft(draftId)
            do {
                let id = try await machine.newThread(options, draftId: draftId).value
                startedOk = true
                drafts.startedNewThread(draftId)
                started = id
            } catch {
                // The prompt is still in the composer, and it's a draft again.
                saveDraft(revive: true)
            }
        }
    }

    /// The screen went: save the draft now.
    func close() {
        saving?.cancel()
        saveDraft()
    }
}

/// A new thread in a project, as the desktop's empty conversation: the
/// project's greeting, then the composer at the bottom with the model,
/// effort, permissions and worktree, and the sand arrow to start it. It
/// slides over the project's hub like a conversation, and is kept as draft
/// `draftId` (Android's `NewThreadScreen`, T-91v8).
struct NewThreadScreen: View {
    let machine: Machine
    let project: String
    let draftId: UUID
    let onBack: () -> Void
    let onStarted: (String) -> Void

    /// The model lives as long as this screen does (`ScreenModel`).
    @State private var holder = ScreenModel<NewThreadModel>()
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        Group {
            if let model = holder.model {
                NewThreadContent(model: model, onBack: onBack, onStarted: onStarted)
            } else {
                HalColors.appBg
            }
        }
        .onAppear {
            if holder.model == nil {
                holder.set(
                    NewThreadModel(
                        machine: machine, project: project, draftId: draftId.uuidString.lowercased(),
                        prefs: .shared, drafts: .shared)
                ) { $0.close() }
            }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase != .active { holder.model?.saveDraft() }
        }
    }
}

private struct NewThreadContent: View {
    let model: NewThreadModel
    let onBack: () -> Void
    let onStarted: (String) -> Void

    @State private var picked: [PhotosPickerItem] = []
    @State private var picking = false
    @FocusState private var focused: Bool
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        @Bindable var model = model
        let machine = model.machine
        let info = machine.projects.first { $0.path == model.project }
        let projectless = isProjectlessKey(model.project)
        let name = info?.name
            ?? (projectless ? Strings.noProjectName : (model.project.trimmingTrailingSlashes as NSString).lastPathComponent)
        // Never for the "No project" group, even before (or without) the list.
        let isGit = info?.git != false && !projectless
        NavigationStack {
            VStack(spacing: 0) {
                // At least the room the composer leaves, so the greeting is
                // centred, and taller when it needs it: it scrolls rather than
                // squashing (large text with the keyboard up).
                GeometryReader { room in
                    ScrollView {
                        VStack(spacing: 10) {
                            if projectless {
                                NoProjectIcon(size: 64)
                            } else if let info {
                                ProjectAvatar(project: info, size: 64)
                            }
                            Text(Strings.newThreadGreeting)
                                .font(.title2.weight(.semibold))
                                .foregroundStyle(HalColors.text)
                            Text(workingIn(name, projectless: projectless))
                                .font(.body)
                                .foregroundStyle(HalColors.textMuted)
                                .multilineTextAlignment(.center)
                                .lineLimit(typeSize.isAccessibilitySize ? nil : 2)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        .padding(.horizontal, 24)
                        .padding(.vertical, 16)
                        .frame(maxWidth: .infinity, minHeight: room.size.height)
                    }
                    .scrollDismissesKeyboard(.interactively)
                    .scrollBounceBehavior(.basedOnSize)
                    .accessibilityIdentifier("newThread.greeting")
                }
            }
            // Over the top, taking no room: it never moves what's under a finger (#592).
            .overlay(alignment: .top) { ConnectionBanner(machine: machine) }
            .safeAreaInset(edge: .bottom, spacing: 0) {
                VStack(spacing: 8) {
                    if let toast = model.toast { ToastView(toast: toast) { model.toast = nil } }
                    notes(offline: !machine.connection.isConnected)
                    if isGit { worktreeChip }
                    composer(isGit: isGit)
                }
                .padding(.horizontal, 14)
                .padding(.bottom, 10)
            }
            .background(HalCanvas())
            .navigationTitle(Strings.newThread)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button(action: onBack) {
                        Image(systemName: "chevron.backward")
                            .foregroundStyle(HalColors.textMuted)
                    }
                    .accessibilityLabel(Strings.backToProject)
                    .accessibilityIdentifier("newThread.back")
                }
                if !model.isEmpty {
                    ToolbarItem(placement: .topBarTrailing) {
                        Button {
                            Haptics.reject()
                            model.discard()
                            onBack()
                        } label: {
                            Image(systemName: "trash").foregroundStyle(HalColors.textMuted)
                        }
                        .accessibilityLabel(Strings.discardDraft)
                        .accessibilityIdentifier("newThread.discard")
                    }
                }
            }
        }
        .environment(\.halMachine, machine)
        .sheet(item: $model.sheet) { sheet in
            switch sheet {
            case .model:
                ModelSheet(
                    selected: { $0.value == model.model?.value && $0.account?.id == model.model?.account?.id },
                    modelName: model.model?.displayName,
                    effortLevels: model.model?.effortLevels ?? [], effort: model.effort, models: model.models,
                    error: model.modelsError, onRetry: model.loadModels, onModel: model.chooseModel,
                    onEffort: model.chooseEffort)
                .environment(\.halMachine, machine)
            case .mode:
                PermissionModeSheet(mode: model.mode, modes: permissionModes(for: model.model)) {
                    model.chooseMode($0)
                    model.sheet = nil
                }
            }
        }
        .photosPicker(isPresented: $picking, selection: $picked, maxSelectionCount: maxPhotos, matching: .images, photoLibrary: .shared())
        .onChange(of: picked) { _, items in
            guard !items.isEmpty else { return }
            model.attachments.add(items)
            picked = []
        }
        // Read the models again once connected, if they failed before.
        .onChange(of: machine.connection.isConnected) { _, connected in
            if connected { model.loadModels() }
        }
        .onChange(of: model.started) { _, id in
            if let id { onStarted(id) }
        }
        .task {
            // Once slid in, so the keyboard doesn't jump mid-animation.
            try? await Task.sleep(for: .milliseconds(400))
            if model.sheet == nil && model.prompt.isEmpty { focused = true }
        }
    }

    private func workingIn(_ name: String, projectless: Bool) -> AttributedString {
        // No folder to name: the group, as the Mac's greeting says it.
        var text = AttributedString(projectless ? Strings.newThreadNoProject(name) : Strings.workingIn(name))
        if let range = text.range(of: name, options: .backwards) {
            text[range].foregroundColor = HalColors.text
            text[range].font = .body.weight(.medium)
        }
        return text
    }

    /// What's in the way above the composer: models that didn't come, or a start waiting.
    @ViewBuilder private func notes(offline: Bool) -> some View {
        if model.models == nil, let error = model.modelsError {
            HStack(spacing: 8) {
                Text(Strings.newThreadModelsFailed(error))
                    .font(.footnote)
                    .foregroundStyle(HalColors.danger)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Button {
                    Haptics.click()
                    model.loadModels()
                } label: {
                    Text(Strings.retry)
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(HalColors.accent)
                        .padding(.horizontal, 4)
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 4)
        }
        if model.starting && offline {
            Text(Strings.newThreadPending)
                .font(.footnote)
                .foregroundStyle(HalColors.textMuted)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 4)
        }
    }

    /// Where the thread works: a new worktree (named from its title on the
    /// Mac), or the main checkout.
    private var worktreeChip: some View {
        let on = model.useWorktree
        return HStack {
            Button {
                Haptics.click()
                model.chooseWorktree(!on)
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "arrow.triangle.branch")
                        .font(.system(size: 13))
                        .foregroundStyle(on ? HalColors.accent : HalColors.textFaint)
                    Text(on ? Strings.newWorktree : Strings.mainCheckout)
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(on ? HalColors.text : HalColors.textMuted)
                        .lineLimit(1)
                }
                .padding(.horizontal, 12)
                .frame(minHeight: 44)
                .background(on ? HalColors.accentSoft : .clear, in: RoundedRectangle(cornerRadius: HalRadii.control))
                .overlay(
                    RoundedRectangle(cornerRadius: HalRadii.control).stroke(on ? HalColors.accent : HalColors.border))
            }
            .buttonStyle(.plain)
            .accessibilityLabel(Strings.newWorktreeHint)
            .accessibilityValue(on ? Strings.newWorktree : Strings.mainCheckout)
            .accessibilityIdentifier("newThread.worktree")
            Spacer()
        }
    }

    /// The composer card, as a thread's: the prompt, then Attach, the model,
    /// the permissions and Start.
    private func composer(isGit: Bool) -> some View {
        @Bindable var model = model
        let loadingModels = model.models == nil && model.modelsError == nil
        return VStack(alignment: .leading, spacing: 0) {
            if !model.attachments.items.isEmpty {
                AttachmentRow(attachments: model.attachments)
                    .padding(.leading, 16)
                    .padding(.trailing, 14)
                    .padding(.bottom, 8)
            }
            TextField(Strings.newThreadPrompt, text: $model.prompt, axis: .vertical)
                .lineLimit(2...8)
                .font(.body)
                .foregroundStyle(HalColors.text)
                .tint(HalColors.accent)
                .focused($focused)
                .textInputAutocapitalization(.sentences)
                .padding(.leading, 16)
                .padding(.trailing, 14)
                .padding(.bottom, 4)
                .accessibilityIdentifier("newThread.prompt")
            HStack(spacing: 2) {
                Button {
                    picking = true
                } label: {
                    Image(systemName: "photo.badge.plus")
                        .font(.system(size: 17))
                        .foregroundStyle(HalColors.textMuted)
                        .frame(width: 44, height: 44)
                        .contentShape(Rectangle())
                }
                .accessibilityLabel(Strings.attachPhotos)
                .accessibilityIdentifier("newThread.attach")
                // The model first; where the mode's name would squeeze it,
                // the mode shows as its shield alone.
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 0) {
                        modelControl(loading: loadingModels)
                        Spacer(minLength: 0)
                        modeChip(compact: false)
                    }
                    HStack(spacing: 0) {
                        modelControl(loading: loadingModels)
                        Spacer(minLength: 0)
                        modeChip(compact: true)
                    }
                }
                .frame(maxWidth: .infinity)
                RoundButton(
                    icon: model.starting ? nil : "arrow.up", iconSize: 15,
                    fill: model.canStart || model.starting ? HalColors.accent : HalColors.surfaceHover,
                    tint: model.canStart ? HalColors.onAccent : HalColors.textFaint, border: nil, label: Strings.start,
                    id: "newThread.start"
                ) {
                    Haptics.confirm()
                    model.start(isGit: isGit)
                }
                .disabled(!model.canStart)
                .overlay {
                    if model.starting { PulsingDot(size: 7, color: HalColors.onAccent).frame(width: 7, height: 7) }
                }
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

    @ViewBuilder private func modelControl(loading: Bool) -> some View {
        if loading {
            HStack(spacing: 8) {
                PulsingDot(size: 6, color: HalColors.textFaint).frame(width: 6, height: 6)
                Text(Strings.gettingModels)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(HalColors.textFaint)
                    .lineLimit(1)
            }
            .frame(minHeight: 40)
            .padding(.leading, 8)
        } else {
            // Never "Default": the models are coming, or (failed) the chip just says Model.
            ModelChip(
                name: model.model?.displayName ?? Strings.modelTitle, effort: model.effort,
                account: model.model?.account
            ) {
                Haptics.click()
                model.sheet = .model
                model.loadModels()
            }
        }
    }

    private func modeChip(compact: Bool) -> some View {
        let name = Strings.modeName(model.mode)
        let tint = model.mode == .fullAccess ? HalColors.warning : HalColors.textMuted
        return ToolbarChip(hint: Strings.modeHint(name)) {
            Haptics.click()
            model.sheet = .mode
        } label: {
            Image(systemName: "checkmark.shield").font(.system(size: 13)).foregroundStyle(tint)
            if !compact {
                Text(name).font(.subheadline.weight(.medium)).foregroundStyle(tint).lineLimit(1).fixedSize()
            }
            Image(systemName: "chevron.down")
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(HalColors.textFaint)
        }
        .accessibilityIdentifier("newThread.mode")
    }
}

/// Wait for `work`, or `limit`, whichever comes first (Kotlin's
/// `withTimeoutOrNull`): past the limit, `work` goes on unwaited for.
func waitAtMost(_ limit: Duration, _ work: @escaping @Sendable () async -> Void) async {
    let once = Once()
    await withCheckedContinuation { (done: CheckedContinuation<Void, Never>) in
        Task {
            await work()
            if once.first() { done.resume() }
        }
        Task {
            try? await Task.sleep(for: limit)
            if once.first() { done.resume() }
        }
    }
}

/// True the first time it's asked, from any thread.
private final class Once: @unchecked Sendable {
    private let lock = NSLock()
    private var done = false

    func first() -> Bool {
        lock.withLock {
            defer { done = true }
            return !done
        }
    }
}
