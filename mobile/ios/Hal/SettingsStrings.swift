import Foundation

/// Settings', Appearance's, notifications' and scanning's own text
/// (Android's `strings.xml`).
extension Strings {
    static let settingsMac = String(localized: "Paired computer")
    static let settingsMacs = String(localized: "Paired computers")
    static let pathLan = String(localized: "Local network")
    static let pathTailscale = String(localized: "Tailscale")
    static let unpairRow = String(localized: "Unpair this phone")

    static let notificationsHeading = String(localized: "Notifications")
    static let notificationsTitle = String(localized: "Thread notifications")
    static let notificationsBody = String(
        localized: "Alert when a thread finishes, fails or needs your input.")
    /// What's covered on iOS so far: no push yet (T-pulb).
    static let notificationsCoverage = String(
        localized:
            "They come while Halicarnassus is open, and for about half a minute after you leave it. Once it's closed or has been in the background longer, notifications need push, which isn't here yet."
    )
    static let notificationsNeedsInput = String(localized: "Needs your input")
    static let notificationsNeedsInputBody = String(localized: "Permission prompts and questions")
    static let notificationsFailed = String(localized: "Errors")
    static let notificationsFailedBody = String(localized: "When a turn stops with an error")
    static let notificationsFinished = String(localized: "Finished")
    static let notificationsFinishedBody = String(localized: "When a turn completes")
    static let notificationsSystem = String(localized: "Notification settings in iOS")
    static let notificationsBlocked = String(localized: "Notifications are off for Halicarnassus in iOS Settings.")
    static let openSettings = String(localized: "Open Settings")

    static let appearance = String(localized: "Appearance")
    static let textSize = String(localized: "Text size")
    static let theme = String(localized: "Theme")
    static let appIcon = String(localized: "App icon")
    static let appIconNote = String(
        localized:
            "Changes your Home Screen icon; iOS confirms each change. There's no Auto (by time of day): iOS can't change the icon while the app is in the background."
    )
    static let previewTitle = String(localized: "Fix the reconnect backoff")
    static let previewBody = String(
        localized: "Capped exponential backoff at 30 seconds and added jitter so phones don't retry in lockstep.")
    static let previewMeta = String(localized: "main · 2m ago")

    static func fontScaleName(_ scale: HalFontScale) -> String {
        switch scale {
        case .compact: String(localized: "Compact")
        case .small: String(localized: "Small")
        case .medium: String(localized: "Medium")
        case .large: String(localized: "Large")
        case .xl: String(localized: "Extra large")
        }
    }

    static func fontScaleShort(_ scale: HalFontScale) -> String {
        switch scale {
        case .compact: String(localized: "XS")
        case .small: String(localized: "S")
        case .medium: String(localized: "M")
        case .large: String(localized: "L")
        case .xl: String(localized: "XL")
        }
    }

    static func themeName(_ theme: HalThemeChoice) -> String {
        switch theme {
        case .system: String(localized: "System")
        case .dark: String(localized: "Dark")
        case .light: String(localized: "Light")
        case .oled: String(localized: "OLED Black")
        case .glass: String(localized: "Glass")
        }
    }

    static func themeBody(_ theme: HalThemeChoice) -> String {
        switch theme {
        case .system: String(localized: "Follow the phone's light and dark setting")
        case .dark: String(localized: "Neutral zinc surfaces with a sand accent")
        case .light: String(localized: "Warm parchment and cream, easy on the eyes")
        case .oled: String(localized: "Pure black backgrounds, so OLED screens switch pixels off")
        case .glass: String(localized: "Cool frosted slate panels with translucent edges")
        }
    }

    static let pairBodyScan = String(
        localized:
            "On the computer, open Settings → Remote, turn on Let devices connect, click Pair a device and scan the code here, or paste its text. Connect this phone to the same Wi-Fi network or use Tailscale."
    )
    static let addMacBody = String(
        localized:
            "On the other computer, open Settings → Remote, click Pair a device and paste its code here. Your existing pairings stay connected."
    )
    static let addMacBodyScan = String(
        localized:
            "On the other computer, open Settings → Remote, click Pair a device and scan the code here, or paste its text. Your existing pairings stay connected."
    )
    static let scanCode = String(localized: "Scan QR code")
    static let scanFailed = String(localized: "That QR code isn't a Halicarnassus pairing code")
    static let scanNew = String(localized: "Scan a new code")
    static let cameraDenied = String(
        localized: "Allow camera access for Halicarnassus in Settings to scan, or paste the code's text.")
    static let cameraUnavailable = String(localized: "The camera can't scan right now. Paste the code's text instead.")
    static let scanHint = String(localized: "Point the camera at the QR code on the computer.")
    static let orPaste = String(localized: "Or paste its text")
}
