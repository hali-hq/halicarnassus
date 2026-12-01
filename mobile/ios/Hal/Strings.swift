import Foundation

/// The app's own text (Android's `strings.xml`).
enum Strings {
    static let unknownHost = String(localized: "Can't find your Mac from this network")
    static let notAnswering = String(
        localized: "Your Mac isn't answering: is it awake, with remote access on?")
    static let timedOut = String(localized: "Your Mac took too long to answer")
    static let notReading = String(localized: "Your Mac stopped taking what this phone sends")
    static let localNetworkDenied = String(
        localized: "Allow Local Network access for Halicarnassus in Settings")

    static let storeUnreadable = String(
        localized: "Your paired Macs can't be read until this device is unlocked. Unlock it and try again.")
    static let storeFailed = String(
        localized: "Your paired Macs can't be read right now. Try again in a moment.")
    static let tryAgain = String(localized: "Try again")
    static let forgetAndPair = String(localized: "Forget them and pair again")

    static let pairTitle = String(localized: "Pair with your Mac")
    static let pairBody = String(
        localized:
            "On your Mac, open Settings → Mobile, turn on Let phones connect, click Pair a phone and paste its code here. Your phone needs to be on the same Wi-Fi as the Mac, or on its Tailscale network."
    )
    static let pasteLabel = String(localized: "Paste the pairing code")
    static let notALink = String(localized: "Not a pairing code from your Mac")
    static let pairAction = String(localized: "Pair")
    static let confirmTitle = String(localized: "Compare the codes")
    static let confirmBody = String(
        localized:
            "Check that your Mac shows the same code, then tap Codes match here and Allow on the Mac."
    )
    static let confirmWaiting = String(localized: "Now click Allow on your Mac.")
    static let codesMatch = String(localized: "Codes match")
    static let codesDiffer = String(localized: "They don't match")
    static let newCode = String(
        localized: "Show a new code on your Mac (Settings → Mobile → Pair a phone) and paste it here.")
    static let pasteNew = String(localized: "Paste a new code")
    static let cancel = String(localized: "Cancel")
    static let unpair = String(localized: "Unpair")
    static let projects = String(localized: "Projects")
    static let noProjects = String(localized: "No projects yet")
    static let pairingNotSaved = String(localized: "This pairing couldn't be saved, so it lasts until the app closes:")

    static func pairing(_ host: String) -> String { String(localized: "Pairing with \(host)…") }
    static func refused(_ host: String) -> String { String(localized: "\(host) didn't pair") }
    static func threads(_ count: Int) -> String {
        count == 1 ? String(localized: "1 thread") : String(localized: "\(count) threads")
    }
}
