import Foundation
import Observation
import UIKit
@preconcurrency import UserNotifications

// Thread notifications (Android's `notifications/`, T-z0fe): a thread
// finished, needs input or failed, as local notifications. They come over a
// Mac's own connection, so only while the app runs or for the half minute
// after it leaves the screen (`Hub.pauseAfter`): notifications while it's
// closed need push (APNs, T-pulb).

/// What the user wants notifications for (Android's `NotificationSettings`).
/// Off until turned on in Settings, which is when the app asks iOS.
struct NotificationSettings: Equatable {
    var enabled = false
    var needsInput = true
    var failed = true
    var finished = true

    func allows(_ kind: NotificationKind) -> Bool {
        guard enabled else { return false }
        switch kind {
        case .needsInput: return needsInput
        case .failed: return failed
        case .finished: return finished
        case .other: return true
        }
    }
}

/// `NotificationSettings`, kept across launches (Android's `NotificationPrefs`).
@MainActor
@Observable
final class NotificationPrefs {
    private(set) var settings: NotificationSettings
    @ObservationIgnored private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        func bool(_ key: String, _ fallback: Bool) -> Bool {
            defaults.object(forKey: key) == nil ? fallback : defaults.bool(forKey: key)
        }
        settings = NotificationSettings(
            enabled: bool(Keys.enabled, false), needsInput: bool(Keys.needsInput, true),
            failed: bool(Keys.failed, true), finished: bool(Keys.finished, true))
    }

    func setEnabled(_ on: Bool) { update { $0.enabled = on } }
    func setNeedsInput(_ on: Bool) { update { $0.needsInput = on } }
    func setFailed(_ on: Bool) { update { $0.failed = on } }
    func setFinished(_ on: Bool) { update { $0.finished = on } }

    /// Back to the defaults (debug builds' `-hal-reset`).
    func reset() {
        for key in [Keys.enabled, Keys.needsInput, Keys.failed, Keys.finished] { defaults.removeObject(forKey: key) }
        settings = NotificationSettings()
    }

    private func update(_ change: (inout NotificationSettings) -> Void) {
        var next = settings
        change(&next)
        guard next != settings else { return }
        settings = next
        defaults.set(next.enabled, forKey: Keys.enabled)
        defaults.set(next.needsInput, forKey: Keys.needsInput)
        defaults.set(next.failed, forKey: Keys.failed)
        defaults.set(next.finished, forKey: Keys.finished)
    }

    private enum Keys {
        static let enabled = "notifications.enabled"
        static let needsInput = "notifications.needsInput"
        static let failed = "notifications.failed"
        static let finished = "notifications.finished"
    }
}

/// How long a notification call waits for iOS before the next one goes.
private let notificationCallTimeout: DispatchTimeInterval = .seconds(30)

/// One thread on one Mac: its notification's identifier.
func threadTag(hostId: String, threadId: String) -> String { "\(hostId):\(threadId)" }

/// Drops a notification that repeats the one just posted for the same
/// thread within a few seconds (a reconnect sending it again), as Android's
/// `NotificationDeduper`.
struct NotificationDeduper {
    private struct Stamp {
        var kind: NotificationKind
        var title: String
        var body: String
        var at: TimeInterval
    }

    var window: TimeInterval = 5
    var maxEntries = 64
    /// The oldest first.
    private var recent: [(key: String, stamp: Stamp)] = []

    init(window: TimeInterval = 5, maxEntries: Int = 64) {
        self.window = window
        self.maxEntries = maxEntries
    }

    mutating func shouldPost(hostId: String, _ info: NotificationInfo, now: TimeInterval) -> Bool {
        let key = threadTag(hostId: hostId, threadId: info.thread)
        if let prev = recent.first(where: { $0.key == key })?.stamp, (0...window).contains(now - prev.at),
            prev.kind == info.kind, prev.title == info.title, prev.body == info.body
        {
            return false
        }
        recent.removeAll { $0.key == key }
        recent.append((key, Stamp(kind: info.kind, title: info.title, body: info.body, at: now)))
        if recent.count > maxEntries { recent.removeFirst(recent.count - maxEntries) }
        return true
    }

    mutating func forget(hostId: String, threadId: String) {
        let key = threadTag(hostId: hostId, threadId: threadId)
        recent.removeAll { $0.key == key }
    }

    mutating func forgetHost(_ hostId: String) {
        recent.removeAll { $0.key.hasPrefix("\(hostId):") }
    }
}

/// What iOS lets the app do, as Settings shows it.
enum NotificationPermission: Equatable {
    /// Not asked yet.
    case notAsked
    case allowed
    case denied
}

/// The text of a thread's notification (Android's `HalNotifications.post`).
struct NotificationText: Equatable {
    var title: String
    var subtitle: String
    var body: String

    init(_ info: NotificationInfo, hostName: String, multiMac: Bool) {
        let kind = Self.kindLabel(info.kind)
        title =
            !info.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? info.title : (!hostName.isEmpty ? hostName : String(localized: "Halicarnassus"))
        subtitle = multiMac && !hostName.isEmpty ? "\(kind) · \(hostName)" : kind
        body = !info.body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? info.body : kind
    }

    static func kindLabel(_ kind: NotificationKind) -> String {
        switch kind {
        case .needsInput: String(localized: "Needs your input")
        case .failed: String(localized: "Stopped with an error")
        case .finished: String(localized: "Finished")
        case .other: String(localized: "Halicarnassus")
        }
    }
}

/// Posts, replaces and clears thread notifications, and opens a thread when
/// one is tapped. One per app, the notification center's delegate from launch,
/// so a tap that launches the app reaches it.
@MainActor
@Observable
final class HalNotifications: NSObject {
    private(set) var permission: NotificationPermission = .notAsked
    @ObservationIgnored let prefs: NotificationPrefs
    /// Whether that thread is on screen now: its notifications are left out.
    @ObservationIgnored var isThreadOnScreen: (_ hostId: String, _ threadId: String) -> Bool = { _, _ in false }
    /// A notification was tapped: show its thread.
    @ObservationIgnored var onOpen: (_ hostId: String, _ threadId: String) -> Void = { _, _ in }
    @ObservationIgnored private var deduper = NotificationDeduper()
    /// Permission requests made: a refresh started before one is dropped.
    @ObservationIgnored private var requests = 0
    @ObservationIgnored private let center = UNUserNotificationCenter.current()
    /// Where posts and removals go, in order, off the main thread: they're
    /// calls to iOS's notification daemon, which can take minutes to answer
    /// when the device is busy. Each waits there for the daemon's answer
    /// (`inOrder`), so a post is in before a removal queued after it.
    @ObservationIgnored private let changes = DispatchQueue(label: "com.halicarnassus.notifications", qos: .utility)

    /// Run `call` on `changes`, the next waiting until it calls back: in
    /// order, without the main thread waiting. A daemon that doesn't answer
    /// in `notificationCallTimeout` lets the next go anyway.
    private nonisolated func inOrder(_ call: @escaping @Sendable (_ done: @escaping @Sendable () -> Void) -> Void) {
        changes.async {
            let answered = DispatchSemaphore(value: 0)
            call { answered.signal() }
            _ = answered.wait(timeout: .now() + notificationCallTimeout)
        }
    }

    /// One group for every thread, as Android's `GROUP_THREADS`.
    static let group = "com.halicarnassus.threads"

    init(prefs: NotificationPrefs) {
        self.prefs = prefs
        super.init()
        center.delegate = self
        refreshPermission()
    }

    /// Read what iOS allows again (Settings may have changed it).
    func refreshPermission() {
        let asked = requests
        Task {
            let status = await center.notificationSettings().authorizationStatus
            // A request answered meanwhile knows better than this read.
            guard requests == asked else { return }
            permission =
                switch status {
                case .notDetermined: .notAsked
                case .denied: .denied
                default: .allowed
                }
        }
    }

    /// Ask iOS (its prompt shows only the first time): whether they're allowed.
    func requestPermission() async -> Bool {
        requests += 1
        let granted = (try? await center.requestAuthorization(options: [.alert, .sound, .badge])) ?? false
        permission = granted ? .allowed : .denied
        return granted
    }

    /// Post or replace the notification for `info.thread` on `hostId`.
    func post(hostId: String, hostName: String, multiMac: Bool, _ info: NotificationInfo) {
        guard prefs.settings.allows(info.kind), permission == .allowed,
            !isThreadOnScreen(hostId, info.thread),
            deduper.shouldPost(hostId: hostId, info, now: ProcessInfo.processInfo.systemUptime)
        else { return }
        let text = NotificationText(info, hostName: hostName, multiMac: multiMac)
        let content = UNMutableNotificationContent()
        content.title = text.title
        content.subtitle = text.subtitle
        content.body = text.body
        content.sound = .default
        content.threadIdentifier = Self.group
        content.userInfo = [Keys.hostId: hostId, Keys.threadId: info.thread]
        content.interruptionLevel = .active
        content.relevanceScore =
            switch info.kind {
            case .needsInput: 1
            case .failed: 0.8
            case .finished, .other: 0.5
            }
        let request = UNNotificationRequest(
            identifier: threadTag(hostId: hostId, threadId: info.thread), content: content, trigger: nil)
        let center = center
        inOrder { done in center.add(request) { _ in done() } }
    }

    /// Clear one thread's notification (withdrawn by the Mac, or opened here).
    /// Only delivered ones: `post`'s have no trigger, so none waits pending,
    /// and `removePendingNotificationRequests` waits for the daemon's answer
    /// while holding the app's connection to it, so a busy daemon held up the
    /// permission prompt behind it (and, on the main thread, the app).
    func cancelThread(hostId: String, threadId: String) {
        deduper.forget(hostId: hostId, threadId: threadId)
        let id = threadTag(hostId: hostId, threadId: threadId)
        let center = center
        inOrder { done in
            center.removeDeliveredNotifications(withIdentifiers: [id])
            done()
        }
    }

    /// Clear every notification of an unpaired Mac.
    func cancelHost(_ hostId: String) {
        deduper.forgetHost(hostId)
        let prefix = "\(hostId):"
        let center = center
        inOrder { done in
            center.getDeliveredNotifications { delivered in
                let ids = delivered.map(\.request.identifier).filter { $0.hasPrefix(prefix) }
                center.removeDeliveredNotifications(withIdentifiers: ids)
                done()
            }
        }
    }

    fileprivate enum Keys {
        static let hostId = "hal_host_id"
        static let threadId = "hal_thread_id"
    }
}

// The completion-handler forms, finished on the main thread: the async ones
// return on another, and UIKit aborts (it updates its snapshot there).
extension HalNotifications: UNUserNotificationCenterDelegate {
    /// In the app too, as a banner: the thread on screen never gets one (`post`).
    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .list, .sound])
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let info = response.notification.request.content.userInfo
        let opened = response.actionIdentifier == UNNotificationDefaultActionIdentifier
        let hostId = info[Keys.hostId] as? String ?? ""
        let threadId = info[Keys.threadId] as? String ?? ""
        let handle = {
            MainActor.assumeIsolated {
                // No thread (an approval waiting on the computer): its projects open.
                if opened, !hostId.isEmpty { self.onOpen(hostId, threadId) }
                completionHandler()
            }
        }
        if Thread.isMainThread {
            handle()
        } else {
            DispatchQueue.main.async(execute: handle)
        }
    }
}
