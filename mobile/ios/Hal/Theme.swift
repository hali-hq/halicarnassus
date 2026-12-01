import SwiftUI
import UIKit

/// The app's colors, light and dark: Android's `LightHalColors` and
/// `DarkHalColors` (the desktop's themes), for the screens built so far. The
/// design pass and the theme choice come later; until then they follow the
/// system's appearance.
enum HalColors {
    static let appBg = dynamic(light: 0xF6F1E4, dark: 0x0E0E10)
    static let sidebarBg = dynamic(light: 0xEDE6D6, dark: 0x131315)
    static let surface = dynamic(light: 0xEBE4D3, dark: 0x18181B)
    static let surfaceRaised = dynamic(light: 0xE6DECC, dark: 0x1F1F23)
    static let surfaceHover = dynamic(light: 0xDFD6C2, dark: 0x26262B)
    static let border = dynamic(light: 0xDBD2BD, dark: 0x26262B)
    static let borderStrong = dynamic(light: 0xCBC0A8, dark: 0x34343B)
    static let text = dynamic(light: 0x2E2A22, dark: 0xE7E7EA)
    static let textMuted = dynamic(light: 0x5F584B, dark: 0xA1A1AA)
    static let textFaint = dynamic(light: 0x8F8676, dark: 0x6B6B76)
    static let accent = dynamic(light: 0x8B6B3D, dark: 0xD8BC8C)
    static let accentSoft = dynamic(light: 0x8B6B3D, dark: 0xD8BC8C, lightAlpha: 0x24, darkAlpha: 0x2A)
    static let selection = dynamic(light: 0x8B6B3D, dark: 0xD8BC8C, lightAlpha: 0x33, darkAlpha: 0x3D)
    static let success = dynamic(light: 0x16A34A, dark: 0x4ADE80)
    static let danger = dynamic(light: 0xDC2626, dark: 0xF87171)
    static let warning = dynamic(light: 0xB45309, dark: 0xFBBF24)
    static let warningSoft = dynamic(light: 0xF59E0B, dark: 0xFBBF24, lightAlpha: 0x1F, darkAlpha: 0x18)
    static let info = dynamic(light: 0x0369A1, dark: 0x7DD3FC)
    /// Text on an accent-filled control.
    static let onAccent = appBg

    /// The categorical colors projects and Macs are tinted with (`projectSeriesIndex`).
    static let series: [Color] = zip(
        [0x2563EB, 0x65A30D, 0x9333EA, 0xD97706, 0x16A34A, 0xDB2777, 0x0D9488, 0x64748B],
        [0x6EA8FE, 0xA3E635, 0xC084FC, 0xFBBF24, 0x4ADE80, 0xF472B6, 0x2DD4BF, 0x94A3B8]
    ).map { dynamic(light: $0, dark: $1) }

    private static func dynamic(
        light: UInt32, dark: UInt32, lightAlpha: UInt32 = 0xFF, darkAlpha: UInt32 = 0xFF
    ) -> Color {
        Color(
            uiColor: UIColor { traits in
                traits.userInterfaceStyle == .dark ? rgb(dark, darkAlpha) : rgb(light, lightAlpha)
            })
    }

    private static func rgb(_ value: UInt32, _ alpha: UInt32) -> UIColor {
        UIColor(
            red: CGFloat((value >> 16) & 0xFF) / 255, green: CGFloat((value >> 8) & 0xFF) / 255,
            blue: CGFloat(value & 0xFF) / 255, alpha: CGFloat(alpha) / 255)
    }
}
