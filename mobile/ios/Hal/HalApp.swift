import SwiftUI

@main
struct HalApp: App {
    @State private var hub = Hub()
    @State private var tabPrefs = ProjectTabPrefs.standard()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootView(hub: hub, tabPrefs: tabPrefs)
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
}
