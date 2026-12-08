import Foundation

/// The app's own text (Android's `strings.xml`).
enum Strings {
    static let unknownHost = String(localized: "Can't find the computer from this network")
    static let notAnswering = String(
        localized: "The computer isn't answering: is it awake, with remote access on?")
    static let timedOut = String(localized: "The computer took too long to answer")
    static let notReading = String(localized: "The computer stopped receiving data from this phone")
    static let localNetworkDenied = String(
        localized: "Allow Local Network access for Halicarnassus in Settings")

    static let storeUnreadable = String(
        localized: "Your paired computers can't be read until this device is unlocked. Unlock it and try again.")
    static let storeFailed = String(
        localized: "Your paired computers can't be read right now. Try again in a moment.")
    static let tryAgain = String(localized: "Try again")
    static let forgetAndPair = String(localized: "Forget them and pair again")

    static let pairTitle = String(localized: "Pair with a computer")
    static let pairBody = String(
        localized:
            "On the computer, open Settings → Remote, turn on Let devices connect, click Pair a device and paste its code here. Connect this phone to the same Wi-Fi network or use Tailscale."
    )
    static let pasteLabel = String(localized: "Paste the pairing code")
    static let notALink = String(localized: "Not a Halicarnassus pairing code")
    static let pairAction = String(localized: "Pair")
    static let confirmTitle = String(localized: "Compare the codes")
    static let confirmBody = String(
        localized:
            "Check that the computer shows the same code, then tap Codes match here and Allow on the computer."
    )
    static let confirmWaiting = String(localized: "Click Allow on the computer.")
    static let codesMatch = String(localized: "Codes match")
    static let codesDiffer = String(localized: "They don't match")
    static let newCode = String(
        localized: "Show a new code on the computer (Settings → Remote → Pair a device) and paste it here.")
    static let pasteNew = String(localized: "Paste a new code")
    static let cancel = String(localized: "Cancel")
    static let unpair = String(localized: "Unpair")
    static let pairingNotSaved = String(localized: "This pairing couldn't be saved, so it lasts until the app closes:")

    static let statusConnected = String(localized: "Connected")
    static let statusConnecting = String(localized: "Connecting…")
    static let statusPairing = String(localized: "Waiting for the computer")
    static let statusWaiting = String(localized: "Offline, retrying")
    static let statusPaused = String(localized: "Paused")
    static let statusRefused = String(localized: "Not allowed")
    static let statusUnreachable = String(localized: "Unreachable")
    static let statusNotPaired = String(localized: "Not paired")
    static let pairAgain = String(localized: "Pair again")
    static let unpairTitle = String(localized: "Unpair this phone?")
    static let settings = String(localized: "Settings")
    static let done = String(localized: "Done")
    static let addMac = String(localized: "Pair another computer")
    static let macs = String(localized: "Computers")
    static let openDrawer = String(localized: "Open drawer")
    static let closeDrawer = String(localized: "Close drawer")
    static let switchProject = String(localized: "Switch project")
    static let drawerProjects = String(localized: "Projects")
    static let drawerNeedsInput = String(localized: "Needs input")
    static let drawerPanels = String(localized: "Panels")
    static let projectsEmpty = String(localized: "No projects on the computer yet")
    static let projectNoThreads = String(localized: "No threads yet")
    static let noProject = String(localized: "Pick a project")
    static let noProjectBody = String(localized: "Open the drawer to choose a project on any of your computers.")
    static let threadsEmpty = String(localized: "No threads here yet")
    static let noMatches = String(localized: "No matching threads")
    static let untitledThread = String(localized: "New thread")
    static let newThread = String(localized: "New thread")
    static let searchThreads = String(localized: "Search threads")
    static let clearSearch = String(localized: "Clear search")
    static let sortRecent = String(localized: "Recent")
    static let sortNeedsInput = String(localized: "Needs input")
    static let sortRunning = String(localized: "Running first")
    static let sortName = String(localized: "Name")
    static let sortTitle = String(localized: "Sort threads")
    static let hubWaiting = String(localized: "Waiting for you")
    static let hubRunning = String(localized: "Running")
    static let collapseSubthreads = String(localized: "Collapse subthreads")
    static let tabThreads = String(localized: "Threads")
    static let tabMore = String(localized: "More")
    static let hubThreadsNeedsInput = String(localized: "Threads, some need your input")
    static let hubThreadsUnseen = String(localized: "Threads, some have finished")
    static let pendingHeading = String(localized: "Waiting to send")
    static let pendingWaiting = String(localized: "Waiting to send · kept while the app is open")
    static let pendingSending = String(localized: "Sending…")
    static let loading = String(localized: "Loading")
    static let waitingPermission = String(localized: "Waiting for permission")
    static let waitingAnswer = String(localized: "Waiting for your answer")
    static let working = String(localized: "Working")
    static let unseen = String(localized: "Finished")
    static let subthreadWaitingPermission = String(localized: "Subthread waiting for permission")
    static let subthreadWaitingAnswer = String(localized: "Subthread waiting for your answer")
    static let hubSubthreadWaiting = String(localized: "Subthread waiting")
    static let ageNow = String(localized: "now")
    static let back = String(localized: "Back")

    static func cantReach(_ host: String) -> String { String(localized: "Can't reach \(host)") }
    static func unpairBody(_ host: String) -> String {
        String(
            localized:
                "It forgets \(host). To use it again, pair with a new code. You can also remove this phone on the computer, in Settings → Remote."
        )
    }
    static func macCount(_ count: Int) -> String {
        count == 1 ? String(localized: "1 computer") : String(localized: "\(count) computers")
    }
    static func threadsRunning(_ threads: Int, _ running: Int) -> String {
        String(localized: "\(Strings.threads(threads)) · \(running) running")
    }
    static func activeFilter(_ count: Int) -> String { String(localized: "Active (\(count))") }
    static func sortLabel(_ sort: ThreadSort) -> String {
        switch sort {
        case .recent: sortRecent
        case .needsInput: sortNeedsInput
        case .runningFirst: sortRunning
        case .name: sortName
        }
    }
    static func expandSubthreads(_ count: Int) -> String {
        count == 1
            ? String(localized: "Expand 1 hidden subthread")
            : String(localized: "Expand \(count) hidden subthreads")
    }
    static func subthreadsWorking(_ count: Int) -> String {
        count == 1 ? String(localized: "1 subthread working") : String(localized: "\(count) subthreads working")
    }
    static func switchMac(_ name: String) -> String { String(localized: "\(name). Switch computer") }
    static func macNeedsInput(_ name: String) -> String { String(localized: "\(name) has threads waiting for you") }
    static func macUnseen(_ name: String) -> String { String(localized: "\(name) has finished threads") }
    static func bgAgents(_ count: Int) -> String {
        count == 1 ? String(localized: "1 background agent") : String(localized: "\(count) background agents")
    }
    static func bgCommands(_ count: Int) -> String {
        count == 1 ? String(localized: "1 background command") : String(localized: "\(count) background commands")
    }
    static func pairing(_ host: String) -> String { String(localized: "Pairing with \(host)…") }
    static func refused(_ host: String) -> String { String(localized: "\(host) didn't pair") }
    static func threads(_ count: Int) -> String {
        count == 1 ? String(localized: "1 thread") : String(localized: "\(count) threads")
    }
    static func pendingNewThread(_ text: String) -> String { String(localized: "New thread: \(text)") }
    static func pendingInThread(_ title: String, _ text: String) -> String { String(localized: "\(title): \(text)") }
}
