import SwiftUI

@main
struct HalApp: App {
    @State private var model = AppModel()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootView(model: model)
                .task { model.start() }
        }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .active: model.becameActive()
            case .background: model.enteredBackground()
            // Control Center, the app switcher, a system alert: still connected.
            default: break
            }
        }
    }
}

/// The pairing screen until a Mac is paired, then that Mac.
struct RootView: View {
    let model: AppModel

    var body: some View {
        switch model.phase {
        case .loading:
            ProgressView()
        case .unreadable(let locked):
            VStack(spacing: 16) {
                Text(locked ? Strings.storeUnreadable : Strings.storeFailed)
                    .multilineTextAlignment(.center)
                    .accessibilityIdentifier("store.unreadable")
                Button(Strings.tryAgain, action: model.retryLoad)
                    .buttonStyle(.borderedProminent)
                    .accessibilityIdentifier("store.retry")
                Button(Strings.forgetAndPair, role: .destructive, action: model.forgetAll)
                    .accessibilityIdentifier("store.forget")
            }
            .padding(32)
        case .ready:
            if let mac = model.active {
                HomeView(mac: mac, onUnpair: model.unpair)
            } else {
                PairView(model: model)
            }
        }
    }
}
