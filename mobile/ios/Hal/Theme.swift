import Observation
import SwiftUI
import UIKit

// The app's theme (Android's `Theme.kt`): the theme choices and text sizes
// Settings → Appearance offers, the palettes they draw in, the colors the
// screens use (`HalColors`), and the radius scale (`HalRadii`).

/// The themes Settings → Appearance offers. System (light or dark, as the
/// phone is) is the default.
enum HalThemeChoice: String, CaseIterable, Identifiable {
    case system, dark, light, oled, glass

    var id: String { rawValue }

    /// The appearance it forces: nil follows the phone.
    var colorScheme: ColorScheme? {
        switch self {
        case .system: nil
        case .light: .light
        case .dark, .oled, .glass: .dark
        }
    }

    /// Which dark palette it draws in (light is always the one).
    var variant: HalVariant {
        switch self {
        case .oled: .oled
        case .glass: .glass
        default: .standard
        }
    }
}

/// The text sizes Settings → Appearance offers, as Android's `HalFontScale`.
/// Each is a step of Dynamic Type from the phone's own size, so the system's
/// accessibility sizes still count: at the phone's default (Large) they come
/// to 82%, 88%, 94%, 100% and 112%, Android's scales.
enum HalFontScale: String, CaseIterable, Identifiable {
    case compact, small, medium, large, xl

    var id: String { rawValue }

    /// Dynamic Type steps from the phone's size.
    var steps: Int {
        switch self {
        case .compact: -3
        case .small: -2
        case .medium: -1
        case .large: 0
        case .xl: 1
        }
    }

    /// The scale at the phone's default size, for the label: Dynamic Type's
    /// steps from Large (14, 15, 16, 17 and 19 points of body's 17).
    /// Android's are 80, 88, 94, 100 and 112.
    var percent: Int {
        switch self {
        case .compact: 82
        case .small: 88
        case .medium: 94
        case .large: 100
        case .xl: 112
        }
    }

    /// The content size for the phone's own `system` one (UIKit's).
    func category(for system: UIContentSizeCategory) -> UIContentSizeCategory {
        UIContentSizeCategory(apply(to: DynamicTypeSize(system) ?? .large))
    }

    /// The phone's size `steps` along, within Dynamic Type's range.
    func apply(to system: DynamicTypeSize) -> DynamicTypeSize {
        let all = DynamicTypeSize.allCases
        let at = all.firstIndex(of: system) ?? all.firstIndex(of: .large) ?? 0
        return all[min(max(at + steps, 0), all.count - 1)]
    }
}

/// The local Appearance choices, kept across launches (Android's `ThemeStore`).
@MainActor
@Observable
final class AppearanceStore {
    private(set) var theme: HalThemeChoice
    private(set) var fontScale: HalFontScale
    @ObservationIgnored private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        theme = HalThemeChoice(rawValue: defaults.string(forKey: themeKey) ?? "") ?? .system
        fontScale = HalFontScale(rawValue: defaults.string(forKey: fontScaleKey) ?? "") ?? .medium
    }

    func set(_ next: HalThemeChoice) {
        guard next != theme else { return }
        theme = next
        defaults.set(next.rawValue, forKey: themeKey)
    }

    func setFontScale(_ next: HalFontScale) {
        guard next != fontScale else { return }
        fontScale = next
        defaults.set(next.rawValue, forKey: fontScaleKey)
    }

    /// Back to the defaults (debug builds' `-hal-reset`).
    func reset() {
        defaults.removeObject(forKey: themeKey)
        defaults.removeObject(forKey: fontScaleKey)
        // Read again rather than set: a launch argument (`-appearance.theme
        // glass`, the design shots') still counts.
        theme = HalThemeChoice(rawValue: defaults.string(forKey: themeKey) ?? "") ?? .system
        fontScale = HalFontScale(rawValue: defaults.string(forKey: fontScaleKey) ?? "") ?? .medium
    }
}

private let themeKey = "appearance.theme"
private let fontScaleKey = "appearance.fontScale"

// MARK: - Palettes

/// The dark palettes besides the standard one: which a dark appearance draws in.
enum HalVariant: Int, Sendable {
    case standard, oled, glass
}

/// One theme's colors, `0xRRGGBBAA`, as desktop `src/ui/theme.rs` and
/// `plugins/themes` name them (Android's `HalColors`).
struct HalPalette: Sendable {
    var isLight: Bool
    var appBg: UInt32
    var sidebarBg: UInt32
    var surface: UInt32
    var surfaceRaised: UInt32
    var surfaceHover: UInt32
    var codeBg: UInt32
    var userBubble: UInt32
    var border: UInt32
    var borderStrong: UInt32
    var text: UInt32
    var textMuted: UInt32
    var textFaint: UInt32
    var accent: UInt32
    var accentHover: UInt32
    var accentSoft: UInt32
    var selection: UInt32
    var success: UInt32
    var danger: UInt32
    var dangerSoft: UInt32
    var warning: UInt32
    var warningSoft: UInt32
    var info: UInt32
    var diffAddBg: UInt32
    var diffDelBg: UInt32
    var series: [UInt32]
    /// Glass's backdrop runs from one to the other, top to bottom.
    var canvasGradient: (top: UInt32, bottom: UInt32)?
    /// A diff's added and removed lines' text, where `success` and `danger`
    /// are too light to read on `codeBg`; nil: those.
    var diffAddText: UInt32?
    var diffDelText: UInt32?

    /// The palette a theme draws in, for a light or dark appearance.
    static func of(variant: HalVariant, dark: Bool) -> HalPalette {
        guard dark else { return .light }
        switch variant {
        case .standard: return .dark
        case .oled: return .oled
        case .glass: return .glass
        }
    }

    /// The palette for a trait collection: its appearance and theme variant.
    static func of(_ traits: UITraitCollection) -> HalPalette {
        of(variant: traits[HalVariantTrait.self], dark: traits.userInterfaceStyle == .dark)
    }

    /// Neutral zinc surfaces with a sand accent (`src/ui/theme.rs`).
    static let dark = HalPalette(
        isLight: false,
        appBg: rgb(0x0E0E10), sidebarBg: rgb(0x131315), surface: rgb(0x18181B),
        surfaceRaised: rgb(0x1F1F23), surfaceHover: rgb(0x26262B), codeBg: rgb(0x141417),
        userBubble: rgb(0x232328), border: rgb(0x26262B), borderStrong: rgb(0x34343B),
        text: rgb(0xE7E7EA), textMuted: rgb(0xA1A1AA), textFaint: rgb(0x6B6B76),
        accent: rgb(0xD8BC8C), accentHover: rgb(0xE4CDA5), accentSoft: rgb(0xD8BC8C, 0x2A),
        selection: rgb(0xD8BC8C, 0x3D), success: rgb(0x4ADE80), danger: rgb(0xF87171),
        dangerSoft: rgb(0xF87171, 0x20), warning: rgb(0xFBBF24), warningSoft: rgb(0xFBBF24, 0x18),
        info: rgb(0x7DD3FC), diffAddBg: rgb(0x4ADE80, 0x18), diffDelBg: rgb(0xF87171, 0x18),
        series: [0x5B92F5, 0xCFA43E, 0xC494F7, 0xE07A3D, 0x52AD6C, 0xE06B92, 0x36AB9A, 0x949CA8].map { rgb($0) })

    /// Warm parchment and cream with a bronze-sand accent (`plugins/themes` LIGHT).
    static let light = HalPalette(
        isLight: true,
        appBg: rgb(0xF6F1E4), sidebarBg: rgb(0xEDE6D6), surface: rgb(0xEBE4D3),
        surfaceRaised: rgb(0xE6DECC), surfaceHover: rgb(0xDFD6C2), codeBg: rgb(0xF1EBDD),
        userBubble: rgb(0xEAE2D0), border: rgb(0xDBD2BD), borderStrong: rgb(0xCBC0A8),
        text: rgb(0x2E2A22), textMuted: rgb(0x5F584B), textFaint: rgb(0x8F8676),
        accent: rgb(0x8B6B3D), accentHover: rgb(0x765A32), accentSoft: rgb(0x8B6B3D, 0x24),
        selection: rgb(0x8B6B3D, 0x33), success: rgb(0x16A34A), danger: rgb(0xDC2626),
        dangerSoft: rgb(0xDC2626, 0x14), warning: rgb(0xB45309), warningSoft: rgb(0xF59E0B, 0x1F),
        info: rgb(0x0369A1), diffAddBg: rgb(0x16A34A, 0x1C), diffDelBg: rgb(0xDC2626, 0x1C),
        series: [0x2563EB, 0x9E6B0B, 0x7E22CE, 0xC8521A, 0x1B8744, 0xCC2968, 0x0D8278, 0x606B7B].map { rgb($0) },
        diffAddText: rgb(0x166534), diffDelText: rgb(0xB91C1C))

    /// Pure black backgrounds for OLED screens (`plugins/themes` OLED).
    static let oled: HalPalette = {
        var p = HalPalette.dark
        p.appBg = rgb(0x000000)
        p.sidebarBg = rgb(0x000000)
        p.surface = rgb(0x0B0B0C)
        p.surfaceRaised = rgb(0x151517)
        p.surfaceHover = rgb(0x1D1D20)
        p.codeBg = rgb(0x000000)
        p.userBubble = rgb(0x161618)
        p.border = rgb(0x1F1F23)
        p.borderStrong = rgb(0x2E2E33)
        return p
    }()

    /// Cool frosted slate (`plugins/themes` GLASS): Glass's translucent
    /// overlays over an opaque slate backdrop.
    static let glass: HalPalette = {
        var p = HalPalette.dark
        p.appBg = rgb(0x23252F)
        p.sidebarBg = rgb(0x1E2029)
        p.surface = rgb(0xFFFFFF, 0x0F)
        p.surfaceRaised = rgb(0x353845, 0xE6)
        p.surfaceHover = rgb(0xFFFFFF, 0x17)
        p.codeBg = rgb(0x000000, 0x21)
        p.userBubble = rgb(0xFFFFFF, 0x14)
        p.border = rgb(0xFFFFFF, 0x1C)
        p.borderStrong = rgb(0xFFFFFF, 0x29)
        p.text = rgb(0xF2F2F5)
        p.textMuted = rgb(0xC3C5CF)
        p.textFaint = rgb(0x9699A8)
        p.accent = rgb(0xDFC69A)
        p.accentHover = rgb(0xEBD6B2)
        p.accentSoft = rgb(0xDFC69A, 0x33)
        p.selection = rgb(0xDFC69A, 0x4D)
        p.canvasGradient = (rgb(0x2A2D3A), rgb(0x1B1D26))
        return p
    }()

    /// `0xRRGGBB` at `alpha` (0–255), as `0xRRGGBBAA`.
    static func rgb(_ value: UInt32, _ alpha: UInt32 = 0xFF) -> UInt32 { value << 8 | alpha }

    /// `top` over `bottom`, as one color (`0xRRGGBBAA`): Android's `compositeOver`.
    static func composite(_ top: UInt32, over bottom: UInt32) -> UInt32 {
        func channel(_ v: UInt32, _ shift: UInt32) -> Double { Double((v >> shift) & 0xFF) / 255 }
        let ta = channel(top, 0)
        let ba = channel(bottom, 0)
        let a = ta + ba * (1 - ta)
        guard a > 0 else { return 0 }
        var out: UInt32 = 0
        for shift in [24, 16, 8] as [UInt32] {
            let mixed = (channel(top, shift) * ta + channel(bottom, shift) * ba * (1 - ta)) / a
            out |= UInt32((mixed * 255).rounded()) << shift
        }
        return out | UInt32((a * 255).rounded())
    }

    /// Opaque raised surface for menus, popovers and sheets.
    var menuBg: UInt32 { Self.composite(surfaceRaised, over: appBg) }
    /// Opaque composites for tinted cards, so scrolling text never shows through.
    var accentCardBg: UInt32 { Self.composite(accentSoft, over: appBg) }
    var warningCardBg: UInt32 { Self.composite(warningSoft, over: appBg) }
    var dangerCardBg: UInt32 { Self.composite(dangerSoft, over: appBg) }
    var surfaceOpaque: UInt32 { Self.composite(surface, over: appBg) }
    /// Opaque `surfaceHover` over `surfaceOpaque`, for UIKit controls (like `UIPasteControl`) that need an opaque fill.
    var surfaceHoverOpaque: UInt32 { Self.composite(surfaceHover, over: surfaceOpaque) }
    /// Opaque `selection` over `sidebarBg`, for cutout rings on selected sidebar rows.
    var selectionOverSidebar: UInt32 { Self.composite(selection, over: sidebarBg) }
    /// A code card's backdrop on the canvas (the vector viewer's).
    var codeCanvas: UInt32 { Self.composite(codeBg, over: appBg) }
    /// Top bars: the canvas's top, so a bar meets Glass's gradient seamlessly.
    var barBg: UInt32 { canvasGradient?.top ?? appBg }
    /// What's under the composer: the canvas's bottom.
    var canvasBottom: UInt32 { canvasGradient?.bottom ?? appBg }
}

/// The theme's dark variant as a UIKit trait, so the colors below (dynamic
/// `UIColor`s) resolve in it, as they do in light or dark. The root view sets
/// it through the environment (`\.halVariant`), which bridges to it.
struct HalVariantTrait: UITraitDefinition {
    static let defaultValue = HalVariant.standard
    static let affectsColorAppearance = true
    static let name = "HalVariant"
}

struct HalVariantKey: EnvironmentKey {
    static let defaultValue = HalVariant.standard
}

extension HalVariantKey: UITraitBridgedEnvironmentKey {
    static func read(from traitCollection: UITraitCollection) -> HalVariant {
        traitCollection[HalVariantTrait.self]
    }

    static func write(to mutableTraits: inout UIMutableTraits, value: HalVariant) {
        mutableTraits[HalVariantTrait.self] = value
    }
}

extension EnvironmentValues {
    var halVariant: HalVariant {
        get { self[HalVariantKey.self] }
        set { self[HalVariantKey.self] = newValue }
    }
}

// MARK: - Colors

/// The colors the screens draw with. Each follows the theme: light or dark
/// as the screen is, and in dark the theme's variant (OLED, Glass).
enum HalColors {
    static let appBg = token(\.appBg)
    static let sidebarBg = token(\.sidebarBg)
    static let surface = token(\.surface)
    static let surfaceRaised = token(\.surfaceRaised)
    static let surfaceHover = token(\.surfaceHover)
    static let codeBg = token(\.codeBg)
    static let userBubble = token(\.userBubble)
    static let border = token(\.border)
    static let borderStrong = token(\.borderStrong)
    static let text = token(\.text)
    static let textMuted = token(\.textMuted)
    static let textFaint = token(\.textFaint)
    static let accent = token(\.accent)
    static let accentHover = token(\.accentHover)
    static let accentSoft = token(\.accentSoft)
    static let selection = token(\.selection)
    static let success = token(\.success)
    static let danger = token(\.danger)
    static let dangerSoft = token(\.dangerSoft)
    static let warning = token(\.warning)
    static let warningSoft = token(\.warningSoft)
    static let info = token(\.info)
    static let diffAddBg = token(\.diffAddBg)
    static let diffAddText = token { $0.diffAddText ?? $0.success }
    static let diffDelText = token { $0.diffDelText ?? $0.danger }
    static let diffDelBg = token(\.diffDelBg)
    static let menuBg = token(\.menuBg)
    static let accentCardBg = token(\.accentCardBg)
    static let warningCardBg = token(\.warningCardBg)
    static let dangerCardBg = token(\.dangerCardBg)
    static let surfaceOpaque = token(\.surfaceOpaque)
    static let surfaceHoverOpaque = token(\.surfaceHoverOpaque)
    static let selectionOverSidebar = token(\.selectionOverSidebar)
    static let codeCanvas = token(\.codeCanvas)
    static let barBg = token(\.barBg)
    static let canvasBottom = token(\.canvasBottom)
    /// Text on an accent-filled control.
    static let onAccent = appBg

    /// The categorical colors projects and Macs are tinted with (`projectSeriesIndex`).
    static let series: [Color] = (0..<8).map { index in token { $0.series[index] } }

    private static func token(_ value: @escaping @Sendable (HalPalette) -> UInt32) -> Color {
        Color(uiColor: UIColor { traits in UIColor(rgba: value(HalPalette.of(traits))) })
    }
}

/// The screens' backdrop: the theme's background, a gradient on Glass,
/// under the bars too (as a plain color background is).
struct HalCanvas: View {
    @Environment(\.halVariant) private var variant
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        backdrop.ignoresSafeArea()
    }

    @ViewBuilder private var backdrop: some View {
        if let gradient = HalPalette.of(variant: variant, dark: scheme == .dark).canvasGradient {
            LinearGradient(
                colors: [Color(rgba: gradient.top), Color(rgba: gradient.bottom)], startPoint: .top,
                endPoint: .bottom)
        } else {
            HalColors.appBg
        }
    }
}

// MARK: - Shapes

/// The corner radius scale shared with the Mac and Android (Android's
/// `HalRadii`; `docs/design/phone-plugin-views-ui.md` §12). Five steps for
/// every rectangular surface; true pills and circles are `Capsule`/`Circle`.
enum HalRadii {
    /// Compact badges, inline tags, swatches.
    static let badge: CGFloat = 4
    /// Items inside a menu, segments inside a control, nested icon tiles.
    static let item: CGFloat = 6
    /// Buttons, inputs, chips, selectable rows, segmented tracks.
    static let control: CGFloat = 8
    /// Leaf content cards.
    static let card: CGFloat = 8
    /// Popovers, dialogs, cards wrapping controls.
    static let menu: CGFloat = 10
    /// Sheets' top corners, the composer, user bubbles.
    static let sheet: CGFloat = 16

    /// For a square icon or avatar tile `size` points wide.
    static func icon(for size: CGFloat) -> CGFloat {
        switch size {
        case ...20: badge
        case ...36: item
        case ...56: control
        default: sheet
        }
    }
}

// MARK: - Applying it

/// The theme and text size on the window, so everything in it follows,
/// sheets and UIKit's alerts included: the appearance, the palette variant,
/// and the content size a step or more from the phone's.
///
/// The phone's own size is read from `UIApplication` (one source of truth),
/// never from the window or the environment, which carry the stepped one:
/// reading those would step it again on every change.
struct HalThemed: ViewModifier {
    let appearance: AppearanceStore

    func body(content: Content) -> some View {
        content
            .environment(\.halVariant, appearance.theme.variant)
            .onChange(of: appearance.theme, initial: true) { _, _ in apply() }
            .onChange(of: appearance.fontScale) { _, _ in apply() }
            // A window that came since, or the phone's text size changed.
            .onReceive(NotificationCenter.default.publisher(for: UIScene.didActivateNotification)) { _ in apply() }
            .onReceive(NotificationCenter.default.publisher(for: UIContentSizeCategory.didChangeNotification)) { _ in
                apply()
            }
    }

    private func apply() {
        let theme = appearance.theme
        // `preferredColorScheme` doesn't always let go when set back to nil.
        let style: UIUserInterfaceStyle =
            switch theme.colorScheme {
            case .light: .light
            case .dark: .dark
            default: .unspecified
            }
        let size = appearance.fontScale.category(for: UIApplication.shared.preferredContentSizeCategory)
        for case let scene as UIWindowScene in UIApplication.shared.connectedScenes {
            for window in scene.windows {
                window.overrideUserInterfaceStyle = style
                window.traitOverrides[HalVariantTrait.self] = theme.variant
                window.traitOverrides.preferredContentSizeCategory = size
            }
        }
    }
}
