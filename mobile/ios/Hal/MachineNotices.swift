import SwiftUI

/// What any Mac says that belongs to no screen in particular (a send or new
/// thread that didn't go, a Cancel that came too late), as a toast over
/// whatever shows: the hub, a thread, or a thread slid away (Android routes
/// them to the visible pane).
struct MachineNotices: View {
    let hub: Hub
    @State private var toast: Toast?

    var body: some View {
        ZStack {
            ForEach(hub.machines) { machine in
                NoticeListener(machine: machine) { text in
                    toast = Toast(seq: (toast?.seq ?? 0) + 1, text: text)
                }
            }
            if let toast {
                ToastView(toast: toast) { self.toast = nil }
                    .padding(.top, 52)
            }
        }
        .animation(.easeOut(duration: 0.2), value: toast)
    }
}

/// Hears one Mac's notices; draws nothing.
private struct NoticeListener: View {
    let machine: Machine
    let onNotice: (String) -> Void

    var body: some View {
        Color.clear
            .frame(width: 0, height: 0)
            .accessibilityHidden(true)
            .onChange(of: machine.notice) { _, notice in
                if let notice { onNotice(notice.text) }
            }
    }
}
