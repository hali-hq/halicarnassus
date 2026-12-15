import Foundation

/// What the last new thread was started with (model, effort, permission
/// mode, worktree), so the next one starts the same way (Android's
/// `NewThreadPrefs`). There's no "Default": a choice made once sticks.
///
/// `read` and `write` are the storage: the app's defaults, or a dictionary
/// in tests.
@MainActor
final class NewThreadPrefs {
    private let read: (String) -> String?
    private let write: (String, String?) -> Void

    init(read: @escaping (String) -> String?, write: @escaping (String, String?) -> Void) {
        self.read = read
        self.write = write
    }

    static let shared: NewThreadPrefs = {
        let defaults = UserDefaults(suiteName: "new-thread") ?? .standard
        return NewThreadPrefs(read: { defaults.string(forKey: $0) }) { key, value in
            if let value { defaults.set(value, forKey: key) } else { defaults.removeObject(forKey: key) }
        }
    }()

    /// The model's value as the Mac lists it (opaque; it may stop being offered).
    var model: String? {
        get { read("model") }
        set { write("model", newValue) }
    }

    var effort: String? {
        get { read("effort") }
        set { write("effort", newValue) }
    }

    /// Auto until one is chosen, as on the desktop.
    var mode: PermissionMode {
        get { permissionModeOf(read("mode")) }
        set { write("mode", permissionModeName(newValue)) }
    }

    /// New worktree until Main checkout is chosen, as on the desktop.
    var newWorktree: Bool {
        get { read("worktree") != "main" }
        set { write("worktree", newValue ? "new" : "main") }
    }
}

let allPermissionModes: [PermissionMode] = [.auto, .ask, .acceptEdits, .plan, .fullAccess]

/// A mode's saved name, as Android saves it (its Kotlin enum name).
func permissionModeName(_ mode: PermissionMode) -> String {
    switch mode {
    case .auto: "AUTO"
    case .ask: "ASK"
    case .acceptEdits: "ACCEPT_EDITS"
    case .plan: "PLAN"
    case .fullAccess: "FULL_ACCESS"
    }
}

/// The modes a thread on `model` may use: its provider's, or every mode when it names none.
func permissionModes(for model: ModelInfo?) -> [PermissionMode] {
    let modes = model?.modes ?? []
    return modes.isEmpty ? allPermissionModes : modes
}

/// `mode` if a thread on `model` may use it, else its provider's first mode.
func modeAllowed(_ mode: PermissionMode, for model: ModelInfo?) -> PermissionMode {
    let modes = permissionModes(for: model)
    return modes.contains(mode) ? mode : modes[0]
}

/// A saved permission mode, or Auto when there's none (or it's from another version).
func permissionModeOf(_ saved: String?) -> PermissionMode {
    allPermissionModes.first { permissionModeName($0) == saved } ?? .auto
}

/// The model a new thread starts on: `wanted` (the user's last) if the Mac
/// still offers it, else the folder's default, else the first.
func pickModel(_ models: [ModelInfo], wanted: String?) -> ModelInfo? {
    models.first { $0.value == wanted } ?? models.first { $0.default } ?? models.first
}

/// The effort for `model`: `wanted` if it takes it, else medium, else its
/// first level; nil only for a model without effort levels.
func pickEffort(_ model: ModelInfo?, wanted: String?) -> String? {
    let levels = model?.effortLevels ?? []
    if levels.isEmpty { return nil }
    if let wanted, levels.contains(wanted) { return wanted }
    return levels.contains("medium") ? "medium" : levels[0]
}
