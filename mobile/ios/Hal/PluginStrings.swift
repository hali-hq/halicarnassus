import Foundation

/// What plugin views and panels say (stage 4), apart from `Strings` so the
/// stages' files merge cleanly.
enum PluginStrings {
    static let panels = String(localized: "Panels")
    static let panelCommands = String(localized: "Panel commands")
    static let closePanels = String(localized: "Close panels")
    static let openPanels = String(localized: "Panels")
    static let panelsEmptyBody = String(localized: "Plugins that support the phone appear here.")
    static let panelsLoading = String(localized: "Loading panels…")
    static let offline = String(localized: "Offline")
    static let offlineBody = String(localized: "Connect to the computer to load panels.")
    static let offlineCached = String(localized: "Offline — showing last view")
    static let retry = String(localized: "Retry")
    static let dismiss = String(localized: "Dismiss")
    static let refusedHint = String(localized: "Allow it on the computer first.")
    static let terminalEmpty = String(localized: "Nothing on the screen yet")
    static let terminalFailed = String(localized: "Couldn't load the terminal")
    static let fileLoading = String(localized: "Loading the file…")
    static let fileEmpty = String(localized: "The file is empty")
    static let fileFailed = String(localized: "Couldn't load the file")
    static let diagram = String(localized: "Diagram")
    static let diagramLoading = String(localized: "Drawing…")
    static let diagramOffline = String(localized: "Offline — showing source")
    static let diagramUnavailable = String(localized: "Diagram unavailable")
    static let expand = String(localized: "Expand")
    static let fit = String(localized: "Fit")
    static let copy = String(localized: "Copy")
    static let copied = String(localized: "Copied")
    static let close = String(localized: "Close")
    static let plainCode = String(localized: "Code")
    static let customizeTabs = String(localized: "Customize tabs")
    static let resetTabs = String(localized: "Reset")
    static let customizeBody = String(localized: "Choose the order of this project's tabs.")
    static let customizeBodyMore = String(
        localized: "Choose the order of this project's tabs. The first three show in the bar; the rest are under More.")
    static let inBar = String(localized: "In the bar")
    static let inMore = String(localized: "Under More")

    static func unsupported(_ what: String) -> String { String(localized: "Update the app to show \(what)") }
    static func slotGone(_ reason: String) -> String { String(localized: "Not shown: \(reason)") }
    static func refusedTitle(_ capability: String, _ plugin: String) -> String {
        String(localized: "“\(capability)” isn't allowed for \(plugin)")
    }
    static func panelsEmpty(_ project: String) -> String { String(localized: "No panels for \(project)") }
    static func loadingOne(_ title: String) -> String { String(localized: "Loading \(title)…") }
    static func offlineOne(_ title: String) -> String { String(localized: "Connect to the computer to view \(title).") }
    static func unavailable(_ title: String) -> String { String(localized: "\(title) isn't available") }
    static func moveUp(_ title: String) -> String { String(localized: "Move \(title) up") }
    static func moveDown(_ title: String) -> String { String(localized: "Move \(title) down") }
}
