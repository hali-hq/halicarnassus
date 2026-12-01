import SwiftUI

// Placeholders for stage 3 (T-1fxf), which replaces this file: the
// navigation (`Navigation.swift`) slides these over the project hub, and
// only needs their signatures.

/// A conversation: its transcript and composer (stage 3). `onBack` slides it
/// away to the hub, where it stays open.
struct ThreadScreen: View {
    let machine: Machine
    let threadId: String
    let onBack: () -> Void

    var body: some View {
        let thread = machine.threads[threadId]
        NavigationStack {
            EmptyState(title: thread?.title ?? Strings.untitledThread, message: Strings.threadComing)
                .accessibilityIdentifier("thread.placeholder")
                .background(HalColors.appBg)
                .navigationTitle(thread?.title ?? Strings.untitledThread)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .topBarLeading) {
                        Button(action: onBack) { Image(systemName: "chevron.backward") }
                            .accessibilityLabel(Strings.back)
                            .accessibilityIdentifier("thread.back")
                    }
                }
        }
    }
}

/// A new thread being written in `project` (stage 3). `onStarted` gets the
/// new thread's id, to open it in its place.
struct NewThreadScreen: View {
    let machine: Machine
    let project: String
    let draftId: UUID
    let onBack: () -> Void
    let onStarted: (String) -> Void

    var body: some View {
        NavigationStack {
            EmptyState(title: Strings.newThread, message: Strings.newThreadComing)
                .accessibilityIdentifier("newThread.placeholder")
                .background(HalColors.appBg)
                .navigationTitle(Strings.newThread)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .topBarLeading) {
                        Button(action: onBack) { Image(systemName: "chevron.backward") }
                            .accessibilityLabel(Strings.back)
                            .accessibilityIdentifier("thread.back")
                    }
                }
        }
    }
}
