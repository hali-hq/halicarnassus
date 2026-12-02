import Observation
import SwiftUI
import UIKit

/// The app icons Settings → Appearance offers, the Mac's seven (Android's
/// `HalAppIcon`). Each but Original is an alternate icon in the asset
/// catalog (`make-icons.sh`), with its art beside it for the picker.
enum HalAppIcon: String, CaseIterable, Identifiable {
    case original, paleBlue, blueprint, midday, goldenHour, night, storm

    var id: String { rawValue }

    /// Its alternate icon's name; nil for the primary one.
    var iconName: String? {
        self == .original ? nil : "AppIcon-\(assetSuffix)"
    }

    /// The same art, for drawing in the app.
    var artName: String { "IconArt-\(assetSuffix)" }

    var label: String {
        switch self {
        case .original: String(localized: "Original")
        case .paleBlue: String(localized: "Pale blue")
        case .blueprint: String(localized: "Blueprint")
        case .midday: String(localized: "Midday")
        case .goldenHour: String(localized: "Golden hour")
        case .night: String(localized: "Night")
        case .storm: String(localized: "Storm")
        }
    }

    /// The icon an alternate icon name stands for (nil: Original).
    init(iconName: String?) {
        self = Self.allCases.first { $0.iconName == iconName } ?? .original
    }

    private var assetSuffix: String {
        switch self {
        case .original: "Original"
        case .paleBlue: "PaleBlue"
        case .blueprint: "Blueprint"
        case .midday: "Midday"
        case .goldenHour: "GoldenHour"
        case .night: "Night"
        case .storm: "Storm"
        }
    }
}

/// Which app icon is on, and switching it (Android's `AppIconStore`). iOS
/// keeps the choice itself, and confirms a switch with an alert of its own.
@MainActor
@Observable
final class AppIconStore {
    private(set) var icon: HalAppIcon
    /// Why the last switch failed, if it did.
    private(set) var problem: String?

    init() {
        icon = HalAppIcon(iconName: UIApplication.shared.alternateIconName)
    }

    func set(_ next: HalAppIcon) {
        problem = nil
        guard UIApplication.shared.supportsAlternateIcons else { return }
        let before = icon
        icon = next
        guard UIApplication.shared.alternateIconName != next.iconName else { return }
        Task {
            do {
                try await UIApplication.shared.setAlternateIconName(next.iconName)
            } catch {
                guard icon == next else { return }
                icon = before
                problem = error.localizedDescription
            }
        }
    }
}

/// An icon's art on a rounded tile, as the picker and the pairing screen show it.
struct HalAppIconArtwork: View {
    let icon: HalAppIcon
    let size: CGFloat
    var radius: CGFloat?

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: radius ?? HalRadii.icon(for: size), style: .continuous)
        Image(icon.artName)
            .resizable()
            .interpolation(.high)
            .aspectRatio(contentMode: .fill)
            .frame(width: size, height: size)
            .clipShape(shape)
            .overlay(shape.strokeBorder(HalColors.borderStrong, lineWidth: 0.75))
            .accessibilityHidden(true)
    }
}
