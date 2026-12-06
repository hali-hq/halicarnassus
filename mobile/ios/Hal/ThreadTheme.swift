import SwiftUI
import UIKit

extension Font {
    /// Code and tool summaries: `size` points at the phone's default text
    /// size, scaled to `typeSize` (Settings' text size on the phone's).
    static func code(_ size: CGFloat, _ typeSize: DynamicTypeSize) -> Font {
        .system(size: typeSize.scaled(size), design: .monospaced)
    }
}

extension DynamicTypeSize {
    /// `size` points at the default size (Large), scaled to this one as body
    /// text is: for text drawn at a fixed size (code, plugin views), so the
    /// text size in Settings reaches it too. `UIFontMetrics` alone goes by
    /// the phone's own size, not SwiftUI's environment.
    func scaled(_ size: CGFloat) -> CGFloat {
        UIFontMetrics(forTextStyle: .body).scaledValue(
            for: size, compatibleWith: UITraitCollection(preferredContentSizeCategory: UIContentSizeCategory(self)))
    }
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
            .background(bg, in: RoundedRectangle(cornerRadius: HalRadii.badge))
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
                .frame(minHeight: 44)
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

/// The app's primary button (Android's filled `Button`): text in the
/// background's color on the accent, as the Allow and Send buttons are; when
/// disabled, faint text in an outline.
struct HalPrimaryButtonStyle: ButtonStyle {
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        let shape = RoundedRectangle(cornerRadius: HalRadii.control, style: .continuous)
        configuration.label
            .font(.body.weight(.semibold))
            .foregroundStyle(isEnabled ? HalColors.onAccent : HalColors.textFaint)
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .frame(maxWidth: .infinity, minHeight: 48)
            .background(isEnabled ? HalColors.accent : .clear, in: shape)
            .overlay(shape.strokeBorder(isEnabled ? .clear : HalColors.border, lineWidth: 1))
            .opacity(configuration.isPressed ? 0.8 : 1)
            .contentShape(shape)
    }
}

/// The app's secondary button: text on the surface, in an outline.
struct HalSecondaryButtonStyle: ButtonStyle {
    var tint: Color = HalColors.text

    func makeBody(configuration: Configuration) -> some View {
        SecondaryButton(configuration: configuration, tint: tint)
    }
}

/// `HalSecondaryButtonStyle`'s button: faint on nothing while disabled.
private struct SecondaryButton: View {
    let configuration: ButtonStyleConfiguration
    let tint: Color
    @Environment(\.isEnabled) private var isEnabled

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: HalRadii.control, style: .continuous)
        let fill = !isEnabled ? Color.clear : configuration.isPressed ? HalColors.surfaceHover : HalColors.surface
        configuration.label
            .font(.body.weight(.medium))
            .foregroundStyle(isEnabled ? tint : HalColors.textFaint)
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .frame(maxWidth: .infinity, minHeight: 48)
            .background(fill, in: shape)
            .overlay(shape.strokeBorder(HalColors.border, lineWidth: 1))
            .contentShape(shape)
    }
}

extension ButtonStyle where Self == HalPrimaryButtonStyle {
    static var halPrimary: HalPrimaryButtonStyle { HalPrimaryButtonStyle() }
}

extension ButtonStyle where Self == HalSecondaryButtonStyle {
    static var halSecondary: HalSecondaryButtonStyle { HalSecondaryButtonStyle() }
}
