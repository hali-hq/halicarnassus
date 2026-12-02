import SwiftUI

/// Text size, theme and app icon (Android's `AppearanceSheet.kt`), as a
/// sheet from the pairing screen (before there's a Settings) and inline in
/// Settings.
struct AppearanceSheet: View {
    let appearance: AppearanceStore
    let icons: AppIconStore
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            ScrollView {
                AppearanceContent(appearance: appearance, icons: icons)
                    .padding(.horizontal, 16)
                    .padding(.top, 4)
                    .padding(.bottom, 20)
            }
            .background(HalColors.menuBg)
            .navigationTitle(Strings.appearance)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(Strings.done) { dismiss() }
                        .accessibilityIdentifier("appearance.done")
                }
            }
        }
        .presentationDragIndicator(.visible)
        .presentationBackground(HalColors.menuBg)
    }
}

/// The pickers themselves, shared by the sheet and Settings.
struct AppearanceContent: View {
    let appearance: AppearanceStore
    let icons: AppIconStore

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            FontSizePicker(selected: appearance.fontScale) { next in
                if next != appearance.fontScale { Haptics.click() }
                appearance.setFontScale(next)
            }
            SectionHeading(Strings.theme).padding(.top, 8)
            VStack(spacing: 8) {
                ForEach(HalThemeChoice.allCases) { theme in
                    ThemeOptionCard(theme: theme, selected: appearance.theme == theme) {
                        if theme != appearance.theme { Haptics.click() }
                        appearance.set(theme)
                    }
                }
            }
            SectionHeading(Strings.appIcon).padding(.top, 10)
            AppIconGrid(selected: icons.icon) { next in
                if next != icons.icon { Haptics.confirm() }
                icons.set(next)
            }
            if let problem = icons.problem {
                Text(problem).font(.footnote).foregroundStyle(HalColors.danger)
            }
            Text(Strings.appIconNote)
                .font(.footnote)
                .foregroundStyle(HalColors.textFaint)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// A section's small heading, as Settings' are.
struct SectionHeading: View {
    let text: String

    init(_ text: String) { self.text = text }

    var body: some View {
        Text(text)
            .font(.footnote.weight(.medium))
            .foregroundStyle(HalColors.textFaint)
            .accessibilityAddTraits(.isHeader)
    }
}

private struct FontSizePicker: View {
    let selected: HalFontScale
    let onSelect: (HalFontScale) -> Void
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // At accessibility sizes, label over value rather than squeezed beside it.
        let row =
            typeSize.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2)) : AnyLayout(HStackLayout())
        VStack(spacing: 8) {
            row {
                SectionHeading(Strings.textSize)
                if !typeSize.isAccessibilitySize { Spacer() }
                Text("\(Strings.fontScaleName(selected)) · \(selected.percent)%")
                    .font(.footnote.weight(.medium))
                    .foregroundStyle(HalColors.textMuted)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("appearance.font.current")
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.top, 2)
            HStack(spacing: 2) {
                ForEach(Array(HalFontScale.allCases.enumerated()), id: \.element) { index, preset in
                    let isSelected = preset == selected
                    let shape = RoundedRectangle(cornerRadius: HalRadii.item, style: .continuous)
                    Button {
                        onSelect(preset)
                    } label: {
                        // Each step's letters a little larger, at a fixed size:
                        // the row shows the steps, whatever the text size.
                        Text(Strings.fontScaleShort(preset))
                            .font(.system(size: 11.5 + CGFloat(index) * 1.1, weight: isSelected ? .semibold : .medium))
                            .foregroundStyle(isSelected ? HalColors.text : HalColors.textMuted)
                            .lineLimit(1)
                            .frame(maxWidth: .infinity, minHeight: 44)
                            .background(isSelected ? HalColors.accentSoft : .clear, in: shape)
                            .overlay(shape.strokeBorder(isSelected ? HalColors.accent : .clear, lineWidth: 1))
                            .contentShape(shape)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(Strings.fontScaleName(preset))
                    .accessibilityAddTraits(isSelected ? .isSelected : [])
                    .accessibilityIdentifier("appearance.font.\(preset.rawValue)")
                }
            }
            .padding(2)
            .background(HalColors.surfaceOpaque, in: RoundedRectangle(cornerRadius: HalRadii.control))
            .overlay(RoundedRectangle(cornerRadius: HalRadii.control).strokeBorder(HalColors.border))
            // The chosen size, there and then.
            VStack(alignment: .leading, spacing: 3) {
                row {
                    Text(Strings.previewTitle)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(HalColors.text)
                        .lineLimit(typeSize.isAccessibilitySize ? nil : 1)
                    if !typeSize.isAccessibilitySize { Spacer(minLength: 8) }
                    Text(Strings.previewMeta)
                        .font(.footnote)
                        .foregroundStyle(HalColors.textFaint)
                        .lineLimit(1)
                }
                Text(Strings.previewBody)
                    .font(.body)
                    .foregroundStyle(HalColors.textMuted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(HalColors.surfaceOpaque, in: RoundedRectangle(cornerRadius: HalRadii.card))
            .overlay(RoundedRectangle(cornerRadius: HalRadii.card).strokeBorder(HalColors.border))
            .accessibilityElement(children: .combine)
            // The text size this screen is drawn at, for the tests (not
            // VoiceOver): a preset must reach sheets, and step the phone's
            // size only once.
            .uiTestValue(String(describing: typeSize))
            .accessibilityIdentifier("appearance.preview")
        }
    }
}

private struct ThemeOptionCard: View {
    let theme: HalThemeChoice
    let selected: Bool
    let onSelect: () -> Void

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: HalRadii.card, style: .continuous)
        Button(action: onSelect) {
            HStack(spacing: 12) {
                ThemeMiniPreview(theme: theme)
                VStack(alignment: .leading, spacing: 2) {
                    Text(Strings.themeName(theme))
                        .font(.body.weight(.medium))
                        .foregroundStyle(HalColors.text)
                    Text(Strings.themeBody(theme))
                        .font(.footnote)
                        .foregroundStyle(HalColors.textMuted)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                if selected {
                    Image(systemName: "checkmark")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(HalColors.accent)
                }
            }
            .padding(10)
            .background(selected ? HalColors.accentSoft : .clear, in: shape)
            .overlay(shape.strokeBorder(selected ? HalColors.accent : HalColors.border, lineWidth: 1))
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
        .accessibilityIdentifier("appearance.theme.\(theme.rawValue)")
    }
}

/// A desktop window in miniature, in a theme's own colors (whatever the app's).
private struct ThemeMiniPreview: View {
    let theme: HalThemeChoice

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: HalRadii.item, style: .continuous)
        Group {
            if theme == .system {
                HStack(spacing: 0) {
                    half(.light)
                    Rectangle().fill(HalColors.borderStrong).frame(width: 1)
                    half(.dark)
                }
            } else {
                window(preview(theme))
            }
        }
        .frame(width: 76, height: 50)
        .clipShape(shape)
        .overlay(shape.strokeBorder(HalColors.borderStrong, lineWidth: 1))
        .accessibilityHidden(true)
    }

    private func half(_ p: HalPalette) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            bar(p.text, width: 22, height: 3.5)
            bar(p.textMuted, width: 16, height: 3)
            Spacer(minLength: 0)
            Circle().fill(Color(rgba: p.accent)).frame(width: 6, height: 6)
        }
        .padding(6)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(rgba: p.appBg))
    }

    private func window(_ p: Preview) -> some View {
        HStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 4) {
                bar(p.textMuted, width: 10, height: 3)
                bar(p.textMuted, width: 8, height: 3).opacity(0.6)
                Spacer(minLength: 0)
            }
            .padding(5)
            .frame(width: 21, alignment: .topLeading)
            .frame(maxHeight: .infinity)
            .background(Color(rgba: p.sidebarBg))
            Rectangle().fill(Color(rgba: p.border)).frame(width: 1)
            VStack(alignment: .leading, spacing: 4) {
                bar(p.text, width: 34, height: 3.5)
                bar(p.textMuted, width: 24, height: 3)
                Spacer(minLength: 0)
                HStack {
                    Spacer(minLength: 0)
                    Circle().fill(Color(rgba: p.accent)).frame(width: 5, height: 5)
                }
                .padding(.horizontal, 3)
                .padding(.vertical, 2.5)
                .background(Color(rgba: p.surface), in: RoundedRectangle(cornerRadius: HalRadii.badge))
                .overlay(
                    RoundedRectangle(cornerRadius: HalRadii.badge).strokeBorder(Color(rgba: p.border), lineWidth: 0.75))
            }
            .padding(5)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
        .background(Color(rgba: p.appBg))
    }

    private func bar(_ rgba: UInt32, width: CGFloat, height: CGFloat) -> some View {
        Capsule().fill(Color(rgba: rgba)).frame(width: width, height: height)
    }

    /// The preview's swatches: opaque, as `plugins/themes` previews them
    /// (Glass's surfaces are see-through in the app).
    private struct Preview {
        var appBg: UInt32
        var sidebarBg: UInt32
        var surface: UInt32
        var border: UInt32
        var text: UInt32
        var textMuted: UInt32
        var accent: UInt32
    }

    private func preview(_ theme: HalThemeChoice) -> Preview {
        if theme == .glass {
            let rgb = HalPalette.rgb
            return Preview(
                appBg: rgb(0x2A2D3A, 0xFF), sidebarBg: rgb(0x23252F, 0xFF), surface: rgb(0x343744, 0xFF),
                border: rgb(0x4A4D5C, 0xFF), text: rgb(0xF2F2F5, 0xFF), textMuted: rgb(0xC3C5CF, 0xFF),
                accent: rgb(0xDFC69A, 0xFF))
        }
        let p = HalPalette.of(variant: theme.variant, dark: theme != .light)
        return Preview(
            appBg: p.appBg, sidebarBg: p.sidebarBg, surface: p.surface, border: p.border, text: p.text,
            textMuted: p.textMuted, accent: p.accent)
    }
}

private struct AppIconGrid: View {
    let selected: HalAppIcon
    let onSelect: (HalAppIcon) -> Void

    var body: some View {
        // Four a row; not lazy, so every tile is there to find.
        let rows = stride(from: 0, to: HalAppIcon.allCases.count, by: 4).map {
            Array(HalAppIcon.allCases[$0..<min($0 + 4, HalAppIcon.allCases.count)])
        }
        Grid(horizontalSpacing: 8, verticalSpacing: 8) {
            ForEach(rows, id: \.first) { row in
                GridRow {
                    ForEach(row) { icon in tile(icon) }
                    ForEach(row.count..<4, id: \.self) { _ in Color.clear.gridCellUnsizedAxes([.vertical]) }
                }
            }
        }
    }

    private func tile(_ icon: HalAppIcon) -> some View {
        let isSelected = icon == selected
        let shape = RoundedRectangle(cornerRadius: HalRadii.card, style: .continuous)
        return Button {
            onSelect(icon)
        } label: {
            VStack(spacing: 6) {
                HalAppIconArtwork(icon: icon, size: 50, radius: HalRadii.item)
                Text(icon.label)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(isSelected ? HalColors.text : HalColors.textMuted)
                    .multilineTextAlignment(.center)
                    .lineLimit(2)
            }
            .padding(.horizontal, 4)
            .padding(.vertical, 10)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            .background(isSelected ? HalColors.accentSoft : .clear, in: shape)
            .overlay(shape.strokeBorder(isSelected ? HalColors.accent : HalColors.border, lineWidth: 1))
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(icon.label)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
        .accessibilityIdentifier("appearance.icon.\(icon.rawValue)")
    }
}
