import SwiftUI

/// The paired Mac: where the connection stands and its projects. A plain
/// screen proving the round trip; stage 2 builds the real one.
struct HomeView: View {
    let mac: MacConnection
    let onUnpair: () -> Void

    var body: some View {
        NavigationStack {
            List {
                Section {
                    Text(describe(mac.connection))
                        .accessibilityIdentifier("home.connection")
                    if let problem = mac.problem {
                        Text(problem).foregroundStyle(.red)
                    }
                }
                Section(Strings.projects) {
                    if mac.projects.isEmpty {
                        Text(Strings.noProjects).foregroundStyle(.secondary)
                    }
                    ForEach(mac.projects, id: \.path) { project in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(project.name)
                            Text(project.path).font(.caption).foregroundStyle(.secondary)
                            Text(Strings.threads(project.threads.count))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        .accessibilityElement(children: .combine)
                        .accessibilityIdentifier("home.project")
                    }
                }
            }
            .navigationTitle(mac.pairing?.hostName ?? "")
            .toolbar {
                Button(Strings.unpair, role: .destructive, action: onUnpair)
                    .accessibilityIdentifier("home.unpair")
            }
        }
    }

    private func describe(_ state: ConnectionState) -> String {
        switch state {
        case .notPaired: String(localized: "Not paired")
        case .connecting: String(localized: "Connecting…")
        case .pairing: String(localized: "Pairing…")
        case .connected(let hostName, let hostVersion):
            String(localized: "Connected to \(hostName) (\(hostVersion))")
        case .waiting(_, let retryInMs, let error, _):
            String(localized: "\(error). Trying again in \(retryInMs / 1000) s")
        case .paused: String(localized: "Paused")
        case .refused(let message): message
        case .unreachable(let reason): reason
        }
    }
}
