import SwiftUI
import UIKit

// What plugin views need of the theme (Android's `ThemeTokens.kt`): the
// token table the core resolves plugins' `Color::Token`s with.

extension UIColor {
    /// From the core's `0xRRGGBBAA`.
    convenience init(rgba: UInt32) {
        self.init(
            red: CGFloat((rgba >> 24) & 0xFF) / 255, green: CGFloat((rgba >> 16) & 0xFF) / 255,
            blue: CGFloat((rgba >> 8) & 0xFF) / 255, alpha: CGFloat(rgba & 0xFF) / 255)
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
/// them, in `palette`'s colors: what `setTheme` takes.
func pluginThemeTokens(_ p: HalPalette) -> [String: UInt32] {
    var tokens: [String: UInt32] = [
        "app-bg": p.appBg, "sidebar-bg": p.sidebarBg, "surface": p.surface,
        "surface-raised": p.surfaceRaised, "surface-hover": p.surfaceHover,
        "code-bg": p.codeBg, "user-bubble": p.userBubble,
        "border": p.border, "border-strong": p.borderStrong, "divider": p.border,
        "text": p.text, "text-muted": p.textMuted, "text-faint": p.textFaint,
        "accent": p.accent, "accent-hover": p.accentHover,
        "accent-soft": p.accentSoft, "selection": p.selection,
        "success": p.success, "danger": p.danger, "danger-soft": p.dangerSoft,
        "warning": p.warning, "warning-soft": p.warningSoft, "info": p.info,
        "diff-add-bg": p.diffAddBg, "diff-del-bg": p.diffDelBg,
    ]
    for (index, rgba) in p.series.enumerated() { tokens["series-\(index + 1)"] = rgba }
    tokens.merge(p.isLight ? lightSyntax : darkSyntax) { $1 }
    for (index, rgba) in (p.isLight ? lightAnsi : darkAnsi).enumerated() { tokens["ansi-\(index)"] = rgba }
    return tokens
}
