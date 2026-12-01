import SwiftUI
import UIKit

/// The conversation's colors and shapes, beyond `HalColors`' and
/// `ThemeTokens.swift`'s (Android's `HalColors` and `HalShapes`). Cards are
/// opaque: the tints composed over the app's background, as Android's
/// `*CardBg`.
extension HalColors {
    static let accentCardBg = pair(
        light: over(0x8B6B3D, 0x24, 0xF6F1E4), dark: over(0xD8BC8C, 0x2A, 0x0E0E10))
    static let dangerCardBg = pair(
        light: over(0xDC2626, 0x14, 0xF6F1E4), dark: over(0xF87171, 0x20, 0x0E0E10))

    private static func pair(light: UInt32, dark: UInt32) -> Color {
        Color(
            uiColor: UIColor { traits in
                let value = traits.userInterfaceStyle == .dark ? dark : light
                return UIColor(
                    red: CGFloat((value >> 16) & 0xFF) / 255, green: CGFloat((value >> 8) & 0xFF) / 255,
                    blue: CGFloat(value & 0xFF) / 255, alpha: 1)
            })
    }

    /// `color` at `alpha` (0–255) over `bg`, as one opaque color.
    private static func over(_ color: UInt32, _ alpha: UInt32, _ bg: UInt32) -> UInt32 {
        let a = Double(alpha) / 255
        var out: UInt32 = 0
        for shift in [16, 8, 0] as [UInt32] {
            let fg = Double((color >> shift) & 0xFF)
            let back = Double((bg >> shift) & 0xFF)
            out |= UInt32((fg * a + back * (1 - a)).rounded()) << shift
        }
        return out
    }
}

/// Corner radii (Android's `HalRadii`).
enum HalRadius {
    static let badge: CGFloat = 4
    static let item: CGFloat = 6
    static let control: CGFloat = 8
    static let card: CGFloat = 8
    static let menu: CGFloat = 10
    static let sheet: CGFloat = 16
}

extension Font {
    /// Code and tool summaries.
    static func code(_ size: CGFloat) -> Font { .system(size: size, design: .monospaced) }
}

/// A word on a soft tint: "Denied", "Needs approval", a question's header.
struct HalPill: View {
    let text: String
    let fg: Color
    let bg: Color

    var body: some View {
        Text(text)
            .font(.caption.weight(.medium))
            .foregroundStyle(fg)
            .lineLimit(1)
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .background(bg, in: RoundedRectangle(cornerRadius: HalRadius.badge))
    }
}

/// A pill-shaped button with an icon and an optional label, in the quiet
/// toolbar style of the composer.
struct ToolbarChip<Label: View>: View {
    let hint: String
    let action: () -> Void
    @ViewBuilder let label: () -> Label

    var body: some View {
        Button(action: action) {
            HStack(spacing: 3) { label() }
                .frame(minHeight: 40)
                .padding(.leading, 6)
                .padding(.trailing, 2)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(hint)
        .accessibilityAddTraits(.isButton)
    }
}
