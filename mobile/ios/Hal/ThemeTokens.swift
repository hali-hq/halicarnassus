import SwiftUI
import UIKit

// What plugin views need of the theme (Android's `ThemeTokens.kt`): the
// colors the app's screens don't use yet, the radius scale, and the token
// table the core resolves plugins' `Color::Token`s with.

extension HalColors {
    static let codeBg = rgbDynamic(light: 0xF1EBDD, dark: 0x141417)
    static let userBubble = rgbDynamic(light: 0xEAE2D0, dark: 0x232328)
    static let accentHover = rgbDynamic(light: 0x765A32, dark: 0xE4CDA5)
    static let dangerSoft = rgbDynamic(light: 0xDC2626, dark: 0xF87171, lightAlpha: 0x14, darkAlpha: 0x20)
    static let diffAddBg = rgbDynamic(light: 0x16A34A, dark: 0x4ADE80, lightAlpha: 0x1C, darkAlpha: 0x18)
    static let diffDelBg = rgbDynamic(light: 0xDC2626, dark: 0xF87171, lightAlpha: 0x1C, darkAlpha: 0x18)
    /// Opaque raised surface for menus, popovers and sheets.
    static let menuBg = composite(surfaceRaised, over: appBg)
    /// Opaque composites for tinted cards, so scrolling text never shows through.
    static let warningCardBg = composite(warningSoft, over: appBg)
    static let surfaceOpaque = composite(surface, over: appBg)
    /// A code card's backdrop on the canvas (the vector viewer's).
    static let codeCanvas = composite(codeBg, over: appBg)

    fileprivate static func rgbDynamic(
        light: UInt32, dark: UInt32, lightAlpha: UInt32 = 0xFF, darkAlpha: UInt32 = 0xFF
    ) -> Color {
        Color(
            uiColor: UIColor { traits in
                let (rgb, alpha) = traits.userInterfaceStyle == .dark ? (dark, darkAlpha) : (light, lightAlpha)
                return UIColor(rgba: rgb << 8 | alpha)
            })
    }

    private static func composite(_ top: Color, over bottom: Color) -> Color {
        Color(
            uiColor: UIColor { traits in
                let t = UIColor(top).resolvedColor(with: traits).rgbaComponents
                let b = UIColor(bottom).resolvedColor(with: traits).rgbaComponents
                let a = t.3 + b.3 * (1 - t.3)
                guard a > 0 else { return .clear }
                func mix(_ x: CGFloat, _ y: CGFloat) -> CGFloat { (x * t.3 + y * b.3 * (1 - t.3)) / a }
                return UIColor(red: mix(t.0, b.0), green: mix(t.1, b.1), blue: mix(t.2, b.2), alpha: a)
            })
    }
}

/// The corner radius scale shared with the Mac and Android
/// (`docs/design/phone-plugin-views-ui.md` §12).
enum HalRadii {
    static let badge: CGFloat = 4
    static let item: CGFloat = 6
    static let control: CGFloat = 8
    static let card: CGFloat = 8
    static let menu: CGFloat = 10
    static let sheet: CGFloat = 16
}

extension UIColor {
    /// From the core's `0xRRGGBBAA`.
    convenience init(rgba: UInt32) {
        self.init(
            red: CGFloat((rgba >> 24) & 0xFF) / 255, green: CGFloat((rgba >> 16) & 0xFF) / 255,
            blue: CGFloat((rgba >> 8) & 0xFF) / 255, alpha: CGFloat(rgba & 0xFF) / 255)
    }

    fileprivate var rgbaComponents: (CGFloat, CGFloat, CGFloat, CGFloat) {
        var r: CGFloat = 0
        var g: CGFloat = 0
        var b: CGFloat = 0
        var a: CGFloat = 0
        if !getRed(&r, green: &g, blue: &b, alpha: &a) {
            var white: CGFloat = 0
            getWhite(&white, alpha: &a)
            (r, g, b) = (white, white, white)
        }
        return (r, g, b, a)
    }

    /// As the core takes it: `0xRRGGBBAA`, sRGB.
    var rgbaValue: UInt32 {
        let (r, g, b, a) = rgbaComponents
        func byte(_ v: CGFloat) -> UInt32 { UInt32((min(max(v, 0), 1) * 255).rounded()) }
        return byte(r) << 24 | byte(g) << 16 | byte(b) << 8 | byte(a)
    }
}

extension Color {
    /// From the core's `0xRRGGBBAA`.
    init(rgba: UInt32) {
        self.init(
            .sRGB, red: Double((rgba >> 24) & 0xFF) / 255, green: Double((rgba >> 16) & 0xFF) / 255,
            blue: Double((rgba >> 8) & 0xFF) / 255, opacity: Double(rgba & 0xFF) / 255)
    }
}

private let darkSyntax: [String: UInt32] = [
    "syntax-comment": 0x6f72_80ff, "syntax-keyword": 0xc099_ffff, "syntax-operator": 0x89dd_ffff,
    "syntax-string": 0x9ece_6aff, "syntax-number": 0xff9e_64ff, "syntax-constant": 0xff9e_64ff,
    "syntax-function": 0x82aa_ffff, "syntax-type": 0x4fd6_beff, "syntax-tag": 0xff75_7fff,
    "syntax-attribute": 0xffc7_77ff, "syntax-variable": 0xe0af_68ff,
]

private let lightSyntax: [String: UInt32] = [
    "syntax-comment": 0x8f86_76ff, "syntax-keyword": 0x7c3a_edff, "syntax-operator": 0x0369_a1ff,
    "syntax-string": 0x2e7d_32ff, "syntax-number": 0xc241_0cff, "syntax-constant": 0xc241_0cff,
    "syntax-function": 0x1d4e_d8ff, "syntax-type": 0x0f76_6eff, "syntax-tag": 0xbe12_3cff,
    "syntax-attribute": 0xa162_07ff, "syntax-variable": 0x9a34_12ff,
]

private let darkAnsi: [UInt32] = [
    0x1f1f_23ff, 0xf871_71ff, 0x4ade_80ff, 0xfbbf_24ff, 0x60a5_faff, 0xc084_fcff, 0x2dd4_bfff, 0xd4d4_d8ff,
    0x6b6b_76ff, 0xfca5_a5ff, 0x86ef_acff, 0xfde6_8aff, 0x93c5_fdff, 0xd8b4_feff, 0x5eea_d4ff, 0xfafa_faff,
]

private let lightAnsi: [UInt32] = [
    0x2e2a_22ff, 0xc628_28ff, 0x2e7d_32ff, 0x9a67_00ff, 0x1d5f_d0ff, 0x8e3f_c4ff, 0x0f7b_8aff, 0x7d75_66ff,
    0x5f58_4bff, 0xe045_3aff, 0x3d9a_46ff, 0xb779_1fff, 0x3b82_f6ff, 0xa855_f7ff, 0x0891_b2ff, 0x4842_3aff,
]

/// Every theme token (`0xRRGGBBAA`) as desktop `src/ui/theme.rs` names
/// them, in the app's colors for `dark` or light: what `setTheme` takes.
func pluginThemeTokens(dark: Bool) -> [String: UInt32] {
    let traits = UITraitCollection(userInterfaceStyle: dark ? .dark : .light)
    func v(_ color: Color) -> UInt32 { UIColor(color).resolvedColor(with: traits).rgbaValue }
    var tokens: [String: UInt32] = [
        "app-bg": v(HalColors.appBg), "sidebar-bg": v(HalColors.sidebarBg), "surface": v(HalColors.surface),
        "surface-raised": v(HalColors.surfaceRaised), "surface-hover": v(HalColors.surfaceHover),
        "code-bg": v(HalColors.codeBg), "user-bubble": v(HalColors.userBubble),
        "border": v(HalColors.border), "border-strong": v(HalColors.borderStrong), "divider": v(HalColors.border),
        "text": v(HalColors.text), "text-muted": v(HalColors.textMuted), "text-faint": v(HalColors.textFaint),
        "accent": v(HalColors.accent), "accent-hover": v(HalColors.accentHover),
        "accent-soft": v(HalColors.accentSoft), "selection": v(HalColors.selection),
        "success": v(HalColors.success), "danger": v(HalColors.danger), "danger-soft": v(HalColors.dangerSoft),
        "warning": v(HalColors.warning), "warning-soft": v(HalColors.warningSoft), "info": v(HalColors.info),
        "diff-add-bg": v(HalColors.diffAddBg), "diff-del-bg": v(HalColors.diffDelBg),
    ]
    for (index, color) in HalColors.series.enumerated() { tokens["series-\(index + 1)"] = v(color) }
    tokens.merge(dark ? darkSyntax : lightSyntax) { $1 }
    for (index, rgba) in (dark ? darkAnsi : lightAnsi).enumerated() { tokens["ansi-\(index)"] = rgba }
    return tokens
}
