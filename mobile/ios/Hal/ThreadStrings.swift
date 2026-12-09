import Foundation

/// The conversation's text (stage 3): Android's `strings.xml`, kept apart
/// from `Strings.swift` so parallel work on other screens merges cleanly.
extension Strings {
    static let macForgotten = String(localized: "That computer is no longer paired with this phone.")
    static let photoUnreadable = String(localized: "Couldn't read that photo.")
    static let retry = String(localized: "Retry")
    static let close = String(localized: "Close")
    static let start = String(localized: "Start")
    static let send = String(localized: "Send")
    static let stop = String(localized: "Stop")
    static let attachPhotos = String(localized: "Add photos")
    static let copy = String(localized: "Copy")
    static let copied = String(localized: "Copied")
    static let codePlain = String(localized: "text")
    static let mdDetails = String(localized: "Details")
    static let expand = String(localized: "Show details")
    static let collapse = String(localized: "Hide details")
    static let showAll = String(localized: "Show all")
    static let collapseMessage = String(localized: "Collapse")
    static let expandCalls = String(localized: "Show calls")
    static let collapseCalls = String(localized: "Hide calls")
    static let scrollToEnd = String(localized: "Jump to the latest")
    static let backToProject = String(localized: "Back to project")
    static let discardDraft = String(localized: "Discard draft")
    static let draft = String(localized: "Draft")
    static let draftDiscarded = String(localized: "Draft discarded")
    static let undo = String(localized: "Undo")
    static let draftNewThread = String(localized: "Not started")
    static let image = String(localized: "Image")
    static let viewPictures = String(localized: "View pictures")
    /// A card of pictures an agent showed, before its title: "Preview · Tab bar fix".
    static let previewCardLabel = String(localized: "Preview")
    static let imageFailed = String(localized: "Couldn't load this image.")
    static let removePhoto = String(localized: "Remove photo")
    static let toolFailed = String(localized: "Failed")
    static let toolSucceeded = String(localized: "Done")
    static let backgroundThread = String(localized: "Background thread")
    static let worktreeMerged = String(localized: "Merged into the default branch")
    static let worktreeUnmerged = String(localized: "Unmerged commits or uncommitted changes")
    static let worktreeFresh = String(localized: "Fresh worktree, no commits yet")

    static let threadRunning = String(localized: "Working")
    static let threadIdle = String(localized: "Idle")
    static let threadCantOpen = String(localized: "Couldn't open this thread")
    static let threadEmpty = String(localized: "No messages yet")
    static let threadWorking = String(localized: "Working…")
    static let thinking = String(localized: "Thought")
    static let thinkingNow = String(localized: "Thinking…")
    static let toolInput = String(localized: "Input")
    static let toolCommand = String(localized: "Command")
    static let toolOutput = String(localized: "Output")
    static let toolError = String(localized: "Error")
    static let toolTruncated = String(localized: "Cut short: the rest is on the computer")
    static let toolNoOutput = String(localized: "(no output)")
    static let itemUnknown = String(localized: "Update the app to see this item")
    static let toolCutTap = String(localized: "Cut short · tap to see all")
    static let openFullInput = String(localized: "Open the full input")
    static let openFullOutput = String(localized: "Open the full output")
    static let fullOutputLoading = String(localized: "Loading all of it…")
    static let fullOutputChanged = String(localized: "This changed since it loaded.")
    static let fullOutputLoadAgain = String(localized: "Load again")
    static let fullOutputRest = String(localized: "This shows the first 8 MB. The rest is on the computer.")
    static let toolSource = String(localized: "Source")
    static let todoDone = String(localized: "Done")
    static let todoInProgress = String(localized: "In progress")
    static let todoPending = String(localized: "Pending")
    static let toolFormatted = String(localized: "Formatted")
    static let toolStepsHeading = String(localized: "Steps")
    static let toolStepsLoading = String(localized: "Loading the steps…")
    static func toolStepsFailed(_ reason: String) -> String {
        String(localized: "Couldn't load the steps: \(reason)")
    }
    static func toolSteps(_ count: Int) -> String {
        count == 1 ? String(localized: "1 step") : String(localized: "\(count) steps")
    }
    static func toolMoreLines(_ count: Int) -> String {
        String(localized: "… \(count) more lines · tap to see all")
    }
    static func fullOutputFailed(_ reason: String) -> String {
        String(localized: "Couldn't load all of it: \(reason)")
    }
    static let needsApproval = String(localized: "Needs approval")
    static let permissionAllow = String(localized: "Allow")
    static let permissionAlways = String(localized: "Always allow")
    static let permissionDeny = String(localized: "Deny")
    static let permissionDenied = String(localized: "Denied")
    static let questionOne = String(localized: "The agent has a question")
    static let questionMany = String(localized: "The agent has some questions")
    static let questionChooseAny = String(localized: "choose any")
    static let questionAnswered = String(localized: "You answered")
    static let questionOther = String(localized: "Something else")
    static let questionOtherHint = String(localized: "Your answer")
    static let questionSubmit = String(localized: "Answer")
    static let turnWorked = String(localized: "Worked")
    static let turnStopped = String(localized: "Interrupted")
    static let turnMaxTurns = String(localized: "Stopped: max turns")
    static let turnFailed = String(localized: "Ended with an error")

    static let composerMessage = String(localized: "Message")
    static let composerSteer = String(localized: "Steer the agent")
    static let modelTitle = String(localized: "Model")
    static let effortTitle = String(localized: "Effort")
    static let modelsLoading = String(localized: "Reading the computer's models…")
    static let modelsRetry = String(localized: "Try again")
    static let modelDefault = String(localized: "Default")
    static let handingOver = String(localized: "Handing over")
    static let moving = String(localized: "Moving")
    static let contextTitle = String(localized: "Context window")
    static let contextBuffer = String(localized: "Autocompact buffer")
    static let contextFree = String(localized: "Free space")
    static let outboxQueued = String(localized: "Queued for after this turn")
    static let outboxQueuedIdle = String(localized: "Waiting to send")
    static let outboxSteering = String(localized: "The agent reads this at its next step")
    static let waitingToSend = String(localized: "Waiting to send")

    static let newThreadPending = String(localized: "Will start when connected")
    static let newThreadGreeting = String(localized: "Let's build")
    /// The "No project" group's name, before the Mac's list says it.
    static let noProjectName = String(localized: "No project")
    /// A chat with no project: `name` is the group's ("No project").
    static func newThreadNoProject(_ name: String) -> String {
        String(localized: "\(name), in a folder of its own")
    }
    static let newThreadPrompt = String(localized: "What should it do?")
    static let mainCheckout = String(localized: "Main checkout")
    static let newWorktree = String(localized: "New worktree")
    static let newWorktreeHint = String(localized: "Work in a new git worktree")
    static let gettingModels = String(localized: "Getting models…")
    static let permissionsTitle = String(localized: "Permissions")

    static func permissionAsk(_ tool: String) -> String { String(localized: "Allow \(tool)?") }
    static let folderGoneRecreate = String(localized: "Recreate worktree")
    static let folderGoneUnlisted = String(localized: "The computer no longer lists this thread.")
    static func folderGoneRefused(_ reason: String) -> String {
        String(localized: "Couldn't move it: \(reason)")
    }
    static func toolCalls(_ count: Int) -> String {
        count == 1 ? String(localized: "1 call") : String(localized: "\(count) calls")
    }
    /// What a folded group's header says of the thoughts in it.
    static func thoughts(_ count: Int) -> String {
        count == 1 ? String(localized: "thought") : String(localized: "\(count) thoughts")
    }
    /// A turn end's label ("Worked", "Interrupted"…) and how long it ran.
    static func turnLasted(_ label: String, _ duration: String) -> String {
        String(localized: "\(label) for \(duration)")
    }
    static func yesterdayTime(_ clock: String) -> String { String(localized: "Yesterday \(clock)") }
    static func modelHint(_ label: String) -> String { String(localized: "Model: \(label). Change model or effort") }
    static func contextHint(_ percent: Int) -> String {
        String(localized: "Context window \(percent)% full. Show breakdown")
    }
    static func noEffort(_ model: String) -> String { String(localized: "\(model) takes no effort setting.") }
    static func modelsFailed(_ why: String) -> String { String(localized: "Couldn't read the models: \(why)") }
    static func handoverTitle(_ provider: String) -> String { String(localized: "Hand over to \(provider)?") }
    static func handoverConfirm(_ model: String) -> String { String(localized: "Hand over to \(model)") }
    static func moveTitle(_ account: String) -> String { String(localized: "Move to \(account)?") }
    static func moveTitleRunning(_ account: String) -> String {
        String(localized: "Move to \(account)? This stops the reply that's running.")
    }
    static func moveConfirm(_ account: String) -> String { String(localized: "Move to \(account)") }
    static func accountHint(_ account: String) -> String { String(localized: "Claude account: \(account)") }
    static func contextUsed(_ used: String, _ max: String) -> String { "\(used) / \(max)" }
    static func contextCompactsAt(_ percent: String, _ at: String) -> String {
        String(localized: "\(percent) used · auto-compacts at \(at)")
    }
    static func contextCompactOff(_ percent: String) -> String {
        String(localized: "\(percent) used · auto-compact off")
    }
    static func outboxFrom(_ sender: String, _ text: String) -> String { String(localized: "From \(sender): \(text)") }
    static func outboxImages(_ text: String, _ count: Int) -> String {
        count == 1 ? String(localized: "\(text) (+1 image)") : String(localized: "\(text) (+\(count) images)")
    }
    static func imagePage(_ page: Int, _ count: Int) -> String { "\(page) / \(count)" }
    static func workingIn(_ project: String) -> String { String(localized: "Working in \(project)") }
    static func newThreadModelsFailed(_ why: String) -> String {
        String(localized: "Couldn't get the models: \(why)")
    }
    static func modeHint(_ mode: String) -> String { String(localized: "Permissions: \(mode). Change permissions") }

    static func modeName(_ mode: PermissionMode) -> String {
        switch mode {
        case .auto: String(localized: "Auto")
        case .ask: String(localized: "Ask")
        case .acceptEdits: String(localized: "Accept edits")
        case .plan: String(localized: "Plan")
        case .fullAccess: String(localized: "Full access")
        }
    }

    static func modeDescription(_ mode: PermissionMode) -> String {
        switch mode {
        case .auto: String(localized: "Routine actions run; risky ones are blocked")
        case .ask: String(localized: "Asks before anything that isn't read-only")
        case .acceptEdits: String(localized: "File edits run; other actions ask")
        case .plan: String(localized: "Plans without changing anything")
        case .fullAccess: String(localized: "Never asks")
        }
    }
}
