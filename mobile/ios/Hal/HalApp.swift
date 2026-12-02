import SwiftUI

@main
struct HalApp: App {
    /// Made with the app, so its notifications' delegate is set before a
    /// tapped notification that launched it arrives.
    @State private var hub = Hub()
    @State private var tabPrefs = ProjectTabPrefs.standard()
    @State private var appearance = HalApp.makeAppearance()
    @State private var icons = AppIconStore()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootView(hub: hub, tabPrefs: tabPrefs)
                .modifier(HalThemed(appearance: appearance))
                .environment(appearance)
                .environment(icons)
                .task { hub.start() }
        }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .active: hub.becameActive()
            case .background: hub.enteredBackground()
            // Control Center, the app switcher, a system alert: still connected.
            default: break
            }
        }
    }

    private static func makeAppearance() -> AppearanceStore {
        let store = AppearanceStore()
        #if DEBUG
            // The UI tests start from the defaults.
            if ProcessInfo.processInfo.arguments.contains("-hal-reset") { store.reset() }
        #endif
        return store
    }
}
