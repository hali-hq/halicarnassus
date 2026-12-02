import SwiftUI

/// A vector scene opened full screen, and what goes with it.
struct ExpandedVector: Identifiable {
    let id = UUID()
    let scene: UiScene
    let title: String?
    /// The source to copy (a code block's), if any.
    let copySource: String?
    let onHotspotAction: ((String) -> Void)?
}

/// A diagram or chart full screen (Android's `VectorViewer.kt`): pinch to
/// zoom (1× to 8×) around the fingers, drag to pan, double-tap to zoom in
/// or back, tap to hide the bar. The zoom goes into the frame the scene is
/// drawn through, so it stays sharp. On the code card's backdrop, so a light
/// theme's dark ink stays legible.
struct VectorViewer: View {
    let expanded: ExpandedVector
    let onDismiss: () -> Void

    @State private var view = VectorView()
    @State private var chrome = true
    @State private var copied = false

    var body: some View {
        ZStack(alignment: .top) {
            HalColors.codeCanvas.ignoresSafeArea()
            SceneCanvas(
                scene: expanded.scene, view: view, panZoom: true, onViewChange: { view = $0 },
                onHotspotAction: expanded.onHotspotAction, onTapBackground: { chrome.toggle() }
            )
            .padding(12)
            .accessibilityIdentifier("viewer.canvas")
            if chrome {
                HStack(spacing: 8) {
                    if let title = expanded.title, !title.isEmpty {
                        Text(title)
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(HalColors.text)
                            .lineLimit(1)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                            .background(HalColors.menuBg.opacity(0.92), in: Capsule())
                            .overlay(Capsule().strokeBorder(HalColors.borderStrong))
                    }
                    Spacer(minLength: 0)
                    if !view.isDefault {
                        Button {
                            Haptics.click()
                            withAnimation(.snappy) { view = VectorView() }
                        } label: {
                            Label(PluginStrings.fit, systemImage: "arrow.down.right.and.arrow.up.left")
                                .font(.subheadline)
                                .foregroundStyle(HalColors.text)
                                .padding(.horizontal, 12)
                                .frame(minHeight: 44)
                                .background(HalColors.menuBg.opacity(0.92), in: Capsule())
                                .overlay(Capsule().strokeBorder(HalColors.borderStrong))
                        }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("viewer.fit")
                    }
                    if let source = expanded.copySource {
                        circleButton(copied ? "checkmark" : "doc.on.doc", copied ? PluginStrings.copied : PluginStrings.copy,
                            tint: copied ? HalColors.success : HalColors.text)
                        {
                            UIPasteboard.general.string = source
                            Haptics.confirm()
                            copied = true
                        }
                    }
                    circleButton("xmark", PluginStrings.close, tint: HalColors.text) {
                        Haptics.click()
                        onDismiss()
                    }
                    .accessibilityIdentifier("viewer.close")
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                .transition(.opacity)
            }
        }
        .animation(.easeOut(duration: 0.15), value: chrome)
        .task(id: copied) {
            guard copied else { return }
            try? await Task.sleep(for: .seconds(1.5))
            copied = false
        }
    }

    private func circleButton(_ icon: String, _ label: String, tint: Color, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: icon)
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(tint)
                .frame(width: 44, height: 44)
                .background(HalColors.menuBg.opacity(0.92), in: Circle())
                .overlay(Circle().strokeBorder(HalColors.borderStrong))
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
    }
}

extension View {
    /// Shows `expanded` full screen over this while it's set.
    func vectorViewer(_ expanded: Binding<ExpandedVector?>) -> some View {
        fullScreenCover(item: expanded) { item in
            VectorViewer(expanded: item) { expanded.wrappedValue = nil }
        }
    }
}
