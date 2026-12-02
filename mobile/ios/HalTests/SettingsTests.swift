import SwiftUI
import XCTest

@testable import Hal

/// Stage 5's logic: the pairing text scanning and pasting share, the
/// appearance and notification preferences, notification text and
/// de-duplication, the palettes and the app icons.
@MainActor
final class SettingsTests: XCTestCase {
    private let mac = "0123456789abcdef"
    private let code = "0123456789abcdef0123456789abcdef"
    private var suite: String!
    private var defaults: UserDefaults!

    override func setUp() {
        suite = "hal-settings-tests-\(UUID().uuidString)"
        defaults = UserDefaults(suiteName: suite)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
    }

    // Pairing text: a scanned QR code's payload and pasted text read alike.

    func testPairingTextScannedOrPasted() throws {
        let link = "HAL-PAIR-3 id=\(mac) code=\(code) ts=mac.tail.ts.net:7841 lan=192.168.1.5:7842"
        let info = try XCTUnwrap(pairingInfo(fromText: link))
        XCTAssertEqual(info.paths.macId, mac)
        XCTAssertEqual(info.paths.lan, "192.168.1.5:7842")
        XCTAssertEqual(info.paths.tailnet, "mac.tail.ts.net:7841")
        // A QR payload's trailing newline, or spaces around pasted text.
        XCTAssertEqual(pairingInfo(fromText: link + "\n")?.paths, info.paths)
        XCTAssertEqual(pairingInfo(fromText: "  \(link)\t ")?.paths, info.paths)
    }

    func testNotAPairingText() {
        XCTAssertNil(pairingInfo(fromText: ""))
        XCTAssertNil(pairingInfo(fromText: "https://example.com"))
        XCTAssertNil(pairingInfo(fromText: "HAL-PAIR-3 nonsense"))
        // An older format, or no way to reach the Mac.
        XCTAssertNil(pairingInfo(fromText: "HAL-PAIR-2 id=\(mac) code=\(code) lan=192.168.1.5:7842"))
        XCTAssertNil(pairingInfo(fromText: "HAL-PAIR-3 id=\(mac) code=\(code)"))
    }

    // Text size

    func testTextSizesStepFromThePhones() {
        XCTAssertEqual(HalFontScale.medium.apply(to: .large), .medium)
        XCTAssertEqual(HalFontScale.compact.apply(to: .large), .xSmall)
        XCTAssertEqual(HalFontScale.large.apply(to: .large), .large)
        XCTAssertEqual(HalFontScale.xl.apply(to: .large), .xLarge)
        // The phone's accessibility sizes still count.
        XCTAssertEqual(HalFontScale.medium.apply(to: .accessibility2), .accessibility1)
        // Kept within Dynamic Type's range.
        XCTAssertEqual(HalFontScale.compact.apply(to: .small), .xSmall)
        XCTAssertEqual(HalFontScale.xl.apply(to: .accessibility5), .accessibility5)
    }

    func testFixedSizesScaleWithTheTextSize() {
        // At the default (Large), a size is itself; Settings' Medium is a step down.
        XCTAssertEqual(DynamicTypeSize.large.scaled(13), 13, accuracy: 0.01)
        XCTAssertLessThan(DynamicTypeSize.medium.scaled(13), 13)
        XCTAssertGreaterThan(DynamicTypeSize.xLarge.scaled(13), 13)
        // The label matches Dynamic Type's step: 14 of body's 17 points.
        XCTAssertEqual(HalFontScale.compact.percent, Int((14.0 / 17 * 100).rounded()))
    }

    func testPresetStepsThePhonesOwnSizeOnce() {
        // From UIKit's category, as the window gets it: one step per preset.
        XCTAssertEqual(HalFontScale.medium.category(for: .large), .medium)
        XCTAssertEqual(HalFontScale.xl.category(for: .large), .extraLarge)
        XCTAssertEqual(HalFontScale.compact.category(for: .large), .extraSmall)
        XCTAssertEqual(HalFontScale.medium.category(for: .accessibilityExtraLarge), .accessibilityLarge)
        // The phone's size, not the stepped one, is what's stepped: asking again
        // with the same phone size gives the same answer.
        let once = HalFontScale.small.category(for: .large)
        XCTAssertEqual(HalFontScale.small.category(for: .large), once)
        XCTAssertEqual(HalFontScale.large.category(for: .unspecified), .large)
    }

    /// Every SF Symbol named in the app's sources exists (a missing one
    /// draws nothing and leaves its gap).
    func testEverySymbolExists() throws {
        let sources = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("Hal")
        let files = try FileManager.default.contentsOfDirectory(at: sources, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "swift" }
        XCTAssertFalse(files.isEmpty, "no sources at \(sources.path)")
        let pattern = try NSRegularExpression(pattern: #"(?:systemName|systemImage):\s*"([^"\\]+)""#)
        var names = Set<String>()
        for file in files {
            let text = try String(contentsOf: file, encoding: .utf8)
            for match in pattern.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
                if let range = Range(match.range(at: 1), in: text) { names.insert(String(text[range])) }
            }
            // The ternaries' other names: `? "a" : "b"` around a systemName.
            for line in text.split(separator: "\n") where line.contains("systemName") || line.contains("systemImage") {
                let quoted = try NSRegularExpression(pattern: #""([a-z0-9]+(?:\.[a-z0-9]+)+)""#)
                let s = String(line)
                for m in quoted.matches(in: s, range: NSRange(s.startIndex..., in: s)) {
                    if let r = Range(m.range(at: 1), in: s) { names.insert(String(s[r])) }
                }
            }
        }
        XCTAssertGreaterThan(names.count, 30, "found too few symbol names to trust: \(names.count)")
        let missing = names.filter { UIImage(systemName: $0) == nil }.sorted()
        XCTAssertEqual(missing, [], "SF Symbols that don't exist")
    }

    func testAppearanceIsKept() {
        let store = AppearanceStore(defaults: defaults)
        XCTAssertEqual(store.theme, .system)
        XCTAssertEqual(store.fontScale, .medium)
        store.set(.glass)
        store.setFontScale(.xl)
        let again = AppearanceStore(defaults: defaults)
        XCTAssertEqual(again.theme, .glass)
        XCTAssertEqual(again.fontScale, .xl)
        again.reset()
        XCTAssertEqual(AppearanceStore(defaults: defaults).theme, .system)
    }

    func testUnknownAppearanceFallsBack() {
        defaults.set("sepia", forKey: "appearance.theme")
        defaults.set("huge", forKey: "appearance.fontScale")
        let store = AppearanceStore(defaults: defaults)
        XCTAssertEqual(store.theme, .system)
        XCTAssertEqual(store.fontScale, .medium)
    }

    // Palettes

    func testThemesDrawInTheirPalettes() {
        XCTAssertEqual(HalPalette.of(variant: .oled, dark: true).appBg, 0x0000_00FF)
        XCTAssertEqual(HalPalette.of(variant: .glass, dark: true).appBg, 0x2325_2FFF)
        XCTAssertEqual(HalPalette.of(variant: .standard, dark: true).appBg, 0x0E0E_10FF)
        // Light is light, whatever the variant.
        XCTAssertEqual(HalPalette.of(variant: .oled, dark: false).appBg, 0xF6F1_E4FF)
        XCTAssertNotNil(HalPalette.glass.canvasGradient)
        XCTAssertNil(HalPalette.dark.canvasGradient)
        XCTAssertEqual(HalThemeChoice.oled.colorScheme, .dark)
        XCTAssertNil(HalThemeChoice.system.colorScheme)
    }

    func testColorsFollowTheThemesTrait() {
        let oled = UITraitCollection { traits in
            traits.userInterfaceStyle = .dark
            traits[HalVariantTrait.self] = .oled
        }
        let dark = UITraitCollection(userInterfaceStyle: .dark)
        func rgba(_ color: Color, _ traits: UITraitCollection) -> UInt32 {
            var (r, g, b, a): (CGFloat, CGFloat, CGFloat, CGFloat) = (0, 0, 0, 0)
            UIColor(color).resolvedColor(with: traits).getRed(&r, green: &g, blue: &b, alpha: &a)
            func byte(_ v: CGFloat) -> UInt32 { UInt32((v * 255).rounded()) }
            return byte(r) << 24 | byte(g) << 16 | byte(b) << 8 | byte(a)
        }
        XCTAssertEqual(rgba(HalColors.appBg, oled), 0x0000_00FF)
        XCTAssertEqual(rgba(HalColors.appBg, dark), 0x0E0E_10FF)
    }

    func testCompositeIsOpaqueOverAnOpaqueBackground() {
        // Glass's raised surface (90% slate) over its backdrop.
        let menu = HalPalette.glass.menuBg
        XCTAssertEqual(menu & 0xFF, 0xFF)
        XCTAssertEqual(HalPalette.composite(0xFFFF_FF00, over: 0x1020_30FF), 0x1020_30FF)
        XCTAssertEqual(HalPalette.composite(0xFFFF_FFFF, over: 0x1020_30FF), 0xFFFF_FFFF)
    }

    func testPluginTokensComeInTheThemesColors() {
        let glass = pluginThemeTokens(.glass)
        let dark = pluginThemeTokens(.dark)
        let light = pluginThemeTokens(.light)
        XCTAssertEqual(glass["accent"], 0xDFC6_9AFF)
        XCTAssertEqual(dark["accent"], 0xD8BC_8CFF)
        XCTAssertEqual(light["app-bg"], 0xF6F1_E4FF)
        XCTAssertEqual(dark["series-1"], 0x5B92_F5FF)
        XCTAssertEqual(dark["series-2"], 0xCFA4_3EFF)
        XCTAssertEqual(light["series-2"], 0x9E6B_0BFF)
        XCTAssertEqual(light["series-8"], 0x606B_7BFF)
        XCTAssertNotNil(glass["series-8"])
        XCTAssertNotNil(glass["ansi-15"])
        XCTAssertNotNil(glass["syntax-keyword"])
        // Opaque composites stay fully opaque on Glass too.
        XCTAssertEqual(HalPalette.glass.selectionOverSidebar & 0xFF, 0xFF)
        XCTAssertEqual(HalPalette.glass.surfaceHoverOpaque & 0xFF, 0xFF)
    }

    // App icons

    func testAppIconNames() {
        XCTAssertNil(HalAppIcon.original.iconName)
        XCTAssertEqual(HalAppIcon.goldenHour.iconName, "AppIcon-GoldenHour")
        for icon in HalAppIcon.allCases {
            XCTAssertEqual(HalAppIcon(iconName: icon.iconName), icon)
            XCTAssertNotNil(UIImage(named: icon.artName), "no art for \(icon)")
        }
        XCTAssertEqual(HalAppIcon(iconName: "AppIcon-Gone"), .original)
    }

    // Notifications

    func testNotificationPrefsDefaultOffAndAreKept() {
        let prefs = NotificationPrefs(defaults: defaults)
        XCTAssertFalse(prefs.settings.enabled, "notifications are on before being asked for")
        XCTAssertFalse(prefs.settings.allows(.finished))
        prefs.setEnabled(true)
        prefs.setFinished(false)
        let again = NotificationPrefs(defaults: defaults)
        XCTAssertTrue(again.settings.allows(.needsInput))
        XCTAssertTrue(again.settings.allows(.failed))
        XCTAssertFalse(again.settings.allows(.finished))
        XCTAssertTrue(again.settings.allows(.other))
        again.reset()
        XCTAssertEqual(NotificationPrefs(defaults: defaults).settings, NotificationSettings())
    }

    func testDeduperDropsRepeatsForAFewSeconds() {
        var deduper = NotificationDeduper(window: 5)
        let done = NotificationInfo(thread: "t1", kind: .finished, title: "Fix it", body: "Done")
        XCTAssertTrue(deduper.shouldPost(hostId: "m", done, now: 100))
        XCTAssertFalse(deduper.shouldPost(hostId: "m", done, now: 103), "a repeat came through")
        // Another Mac, another thread, or other news: all come through.
        XCTAssertTrue(deduper.shouldPost(hostId: "n", done, now: 103))
        XCTAssertTrue(deduper.shouldPost(hostId: "m", NotificationInfo(thread: "t2", kind: .finished, title: "Fix it", body: "Done"), now: 103))
        let failed = NotificationInfo(thread: "t1", kind: .failed, title: "Fix it", body: "Done")
        XCTAssertTrue(deduper.shouldPost(hostId: "m", failed, now: 104))
        // After the window, the same again comes through.
        XCTAssertTrue(deduper.shouldPost(hostId: "m", failed, now: 110))
        // Forgotten (opened, withdrawn), it comes through at once.
        deduper.forget(hostId: "m", threadId: "t1")
        XCTAssertTrue(deduper.shouldPost(hostId: "m", failed, now: 110.5))
        deduper.forgetHost("m")
        XCTAssertTrue(deduper.shouldPost(hostId: "m", failed, now: 111))
    }

    func testDeduperKeepsAFewEntries() {
        var deduper = NotificationDeduper(window: 5, maxEntries: 2)
        func info(_ thread: String) -> NotificationInfo {
            NotificationInfo(thread: thread, kind: .finished, title: "", body: "")
        }
        XCTAssertTrue(deduper.shouldPost(hostId: "m", info("a"), now: 1))
        XCTAssertTrue(deduper.shouldPost(hostId: "m", info("b"), now: 1))
        XCTAssertTrue(deduper.shouldPost(hostId: "m", info("c"), now: 1))
        // "a" fell out, so it isn't a repeat any more.
        XCTAssertTrue(deduper.shouldPost(hostId: "m", info("a"), now: 2))
        XCTAssertFalse(deduper.shouldPost(hostId: "m", info("c"), now: 2))
    }

    func testNotificationText() {
        let info = NotificationInfo(thread: "t", kind: .needsInput, title: "Fix the backoff", body: "Allow Bash?")
        let one = NotificationText(info, hostName: "Studio Mac", multiMac: false)
        XCTAssertEqual(one.title, "Fix the backoff")
        XCTAssertEqual(one.subtitle, "Needs your input")
        XCTAssertEqual(one.body, "Allow Bash?")
        XCTAssertEqual(NotificationText(info, hostName: "Studio Mac", multiMac: true).subtitle, "Needs your input · Studio Mac")
        // Blank title and body: the Mac's name, and what happened.
        let blank = NotificationText(
            NotificationInfo(thread: "t", kind: .finished, title: " ", body: ""), hostName: "Studio Mac", multiMac: false)
        XCTAssertEqual(blank.title, "Studio Mac")
        // Newlines count as blank, as Kotlin's isBlank.
        let newlines = NotificationText(
            NotificationInfo(thread: "t", kind: .finished, title: "\n", body: " \n"), hostName: "Studio Mac",
            multiMac: false)
        XCTAssertEqual(newlines.title, "Studio Mac")
        XCTAssertEqual(newlines.body, "Finished")
        XCTAssertEqual(blank.body, "Finished")
        XCTAssertEqual(
            NotificationText(NotificationInfo(thread: "t", kind: .failed, title: "", body: ""), hostName: "", multiMac: true)
                .title,
            "Halicarnassus")
        XCTAssertEqual(threadTag(hostId: "mac", threadId: "t1"), "mac:t1")
    }
}
