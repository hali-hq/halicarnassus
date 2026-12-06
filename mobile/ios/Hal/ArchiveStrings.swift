import Foundation

/// The archive's text (archived threads in the hub, read only, and archiving
/// live ones), kept apart so parallel work on other screens merges cleanly.
extension Strings {
    static let questionUnanswered = String(localized: "Not answered")
    static let threadsActive = String(localized: "Active")
    static let threadsArchived = String(localized: "Archived")
    static let threadsShowing = String(localized: "Show threads")
    static let archivedEmpty = String(localized: "No archived threads")
    static let archivedNoMatches = String(localized: "No archived threads match")
    static let archivedCantLoad = String(localized: "Couldn't load archived threads")
    static let searchArchived = String(localized: "Search archived threads")
    static let archive = String(localized: "Archive")
    static let restore = String(localized: "Restore")
    static let delete = String(localized: "Delete")
    static let threadArchived = String(localized: "Thread archived")
    static let threadRestored = String(localized: "Thread restored")
    static let threadDeleted = String(localized: "Thread deleted")
    static let archivedThread = String(localized: "Archived thread")
    static let archivedReadOnly = String(localized: "Read only. Restore it to carry on.")
    static let deleteThreadTitle = String(localized: "Delete thread permanently?")
    static let deleteThreadBody = String(localized: "This can't be undone.")
    static let archiveBusyTitle = String(localized: "Stop and archive?")
    static let archiveBusyBody = String(localized: "This thread is still running or waiting for input. Stop and archive it?")
    static let stopAndArchive = String(localized: "Stop and archive")
    static let threadMenu = String(localized: "Thread actions")
    static let archiveMoved = String(localized: "This thread was restored or deleted since. Go back and look again.")
    static func threadActionsFor(_ title: String) -> String { String(localized: "Actions for \(title)") }
    static let archivedJustNow = String(localized: "archived just now")
    static func archivedAgo(_ age: String) -> String { String(localized: "archived \(age) ago") }
    static func archivedOn(_ date: String) -> String { String(localized: "archived \(date)") }
}

/// When a thread was archived, as its row says: "archived 2h ago", or the
/// date from a week on.
func archivedWhen(_ seconds: Int64, now: Date = .now) -> String {
    let nowSeconds = Int64(now.timeIntervalSince1970)
    if nowSeconds - seconds < 60 { return Strings.archivedJustNow }
    if let age = shortAge(seconds, now: nowSeconds) { return Strings.archivedAgo(age) }
    return Strings.archivedOn(shortRelativeTime(seconds, now: now))
}
