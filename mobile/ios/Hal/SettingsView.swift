import SwiftUI
import UIKit

/// Settings, from the drawer (Android's `SettingsScreen`): every paired Mac
/// with its connection, its paths and Unpair; notifications; and Appearance
/// (text size, theme, app icon).
struct SettingsView: View {
    let hub: Hub
    @Environment(AppearanceStore.self) private var appearance
    @Environment(AppIconStore.self) private var icons
    @Environment(\.dismiss) private var dismiss
    @State private var unpairing: Machine?

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    if !hub.machines.isEmpty {
                        SectionHeading(hub.machines.count > 1 ? Strings.settingsMacs : Strings.settingsMac)
                    }
                    ForEach(hub.machines) { machine in
                        PairedMacCard(machine: machine) {
                            Haptics.click()
                            unpairing = machine
                        }
                    }
                    NotificationsSection(notifications: hub.notifications)
                        .padding(.top, hub.machines.isEmpty ? 0 : 6)
                    // Its first heading (Text size) heads it, as on Android.
                    AppearanceContent(appearance: appearance, icons: icons).padding(.top, 6)
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 14)
                .frame(maxWidth: 640)
                .frame(maxWidth: .infinity)
            }
            .background(HalCanvas())
            .accessibilityIdentifier("settings.list")
            .navigationTitle(Strings.settings)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(Strings.done) { dismiss() }
                        .accessibilityIdentifier("settings.done")
                }
            }
            .confirmationDialog(
                Strings.unpairTitle,
                isPresented: Binding(get: { unpairing != nil }, set: { if !$0 { unpairing = nil } }),
                titleVisibility: .visible, presenting: unpairing
            ) { machine in
                Button(Strings.unpair, role: .destructive) {
                    Haptics.reject()
                    // The last one: back to pairing, with nothing to settle.
                    if hub.machines.count == 1 { dismiss() }
                    machine.unpair()
                }
                .accessibilityIdentifier("settings.confirmUnpair")
            } message: { machine in
                Text(Strings.unpairBody(machine.displayName))
            }
        }
    }
}

/// A card with a border, as Settings' sections are.
private struct SettingsCard<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(spacing: 0, content: content)
            .frame(maxWidth: .infinity)
            .background(HalColors.surfaceOpaque, in: RoundedRectangle(cornerRadius: HalRadii.card))
            .overlay(RoundedRectangle(cornerRadius: HalRadii.card).strokeBorder(HalColors.border))
    }
}

private struct CardDivider: View {
    var body: some View {
        Rectangle().fill(HalColors.border.opacity(0.6)).frame(height: 1)
    }
}

/// An icon on a square tile, leading a card's row.
private struct IconTile: View {
    let systemName: String

    var body: some View {
        Image(systemName: systemName)
            .font(.system(size: 17))
            .foregroundStyle(HalColors.textMuted)
            .frame(width: 36, height: 36)
            .background(HalColors.surfaceHover, in: RoundedRectangle(cornerRadius: HalRadii.item))
            .accessibilityHidden(true)
    }
}

private struct PairedMacCard: View {
    let machine: Machine
    let onUnpair: () -> Void

    var body: some View {
        let connected = machine.connection.isConnected
        SettingsCard {
            HStack(spacing: 12) {
                IconTile(systemName: "laptopcomputer")
                VStack(alignment: .leading, spacing: 2) {
                    Text(machine.displayName)
                        .font(.body.weight(.medium))
                        .foregroundStyle(HalColors.text)
                        .lineLimit(1)
                    HStack(spacing: 6) {
                        Circle().fill(connectionColor(machine.connection)).frame(width: 7, height: 7)
                        Text(connectionLine(machine.connection))
                            .font(.footnote)
                            .foregroundStyle(connected ? HalColors.textMuted : HalColors.warning)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
            .accessibilityElement(children: .combine)
            if let mac = machine.pairing, mac.lan != nil || mac.tailnet != nil {
                CardDivider()
                VStack(spacing: 6) {
                    if let lan = mac.lan { PathRow(label: Strings.pathLan, value: lan) }
                    if let tailnet = mac.tailnet { PathRow(label: Strings.pathTailscale, value: tailnet) }
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
            }
            CardDivider()
            Button(action: onUnpair) {
                HStack(spacing: 10) {
                    Image(systemName: "minus.circle").font(.system(size: 16))
                    Text(Strings.unpairRow).font(.callout.weight(.medium))
                    Spacer(minLength: 0)
                }
                .foregroundStyle(HalColors.danger)
                .padding(.horizontal, 14)
                .frame(minHeight: 48)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("\(Strings.unpair) \(machine.displayName)")
            .accessibilityIdentifier("settings.unpair")
        }
    }
}

private struct PathRow: View {
    let label: String
    let value: String
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // At accessibility sizes, the address under its label, whole.
        let stacked = typeSize.isAccessibilitySize
        let layout = stacked ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2)) : AnyLayout(HStackLayout(spacing: 10))
        layout {
            Text(label).font(.footnote).foregroundStyle(HalColors.textMuted).fixedSize(horizontal: !stacked, vertical: false)
            Text(value)
                .font(.footnote.monospaced())
                .foregroundStyle(HalColors.textFaint)
                .lineLimit(stacked ? nil : 1)
                .truncationMode(.middle)
                .frame(maxWidth: .infinity, alignment: stacked ? .leading : .trailing)
        }
        .accessibilityElement(children: .combine)
    }
}

/// Thread notifications: on or off (asking iOS the first time it's turned
/// on), which kinds, and what's covered without push.
private struct NotificationsSection: View {
    let notifications: HalNotifications
    @Environment(\.openURL) private var openURL
    /// Turned on but iOS said no: say where to allow them.
    @State private var refused = false

    var body: some View {
        let prefs = notifications.prefs
        let settings = prefs.settings
        let allowed = notifications.permission == .allowed
        VStack(alignment: .leading, spacing: 10) {
            SectionHeading(Strings.notificationsHeading)
            SettingsCard {
                ToggleRow(
                    title: Strings.notificationsTitle, subtitle: Strings.notificationsBody,
                    isOn: settings.enabled && allowed, id: "settings.notifications", icon: "bell"
                ) { on in
                    Haptics.click()
                    toggle(on)
                }
                if refused || (settings.enabled && notifications.permission == .denied) {
                    CardDivider()
                    HStack(spacing: 10) {
                        Text(Strings.notificationsBlocked)
                            .font(.footnote)
                            .foregroundStyle(HalColors.warning)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        Button(action: openSystemSettings) {
                            Text(Strings.openSettings)
                                .font(.footnote.weight(.medium))
                                .foregroundStyle(HalColors.accent)
                                .frame(minHeight: 44)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                }
                if settings.enabled && allowed {
                    CardDivider()
                    ToggleRow(
                        title: Strings.notificationsNeedsInput, subtitle: Strings.notificationsNeedsInputBody,
                        isOn: settings.needsInput, id: "settings.notifications.needsInput"
                    ) { on in
                        Haptics.click()
                        prefs.setNeedsInput(on)
                    }
                    CardDivider()
                    ToggleRow(
                        title: Strings.notificationsFailed, subtitle: Strings.notificationsFailedBody,
                        isOn: settings.failed, id: "settings.notifications.failed"
                    ) { on in
                        Haptics.click()
                        prefs.setFailed(on)
                    }
                    CardDivider()
                    ToggleRow(
                        title: Strings.notificationsFinished, subtitle: Strings.notificationsFinishedBody,
                        isOn: settings.finished, id: "settings.notifications.finished"
                    ) { on in
                        Haptics.click()
                        prefs.setFinished(on)
                    }
                    CardDivider()
                    Button(action: openSystemSettings) {
                        HStack {
                            Text(Strings.notificationsSystem).font(.subheadline).foregroundStyle(HalColors.textMuted)
                            Spacer()
                            Image(systemName: "chevron.right")
                                .font(.footnote.weight(.semibold))
                                .foregroundStyle(HalColors.textFaint)
                        }
                        .padding(.horizontal, 14)
                        .frame(minHeight: 48)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
            Text(Strings.notificationsCoverage)
                .font(.footnote)
                .foregroundStyle(HalColors.textFaint)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityIdentifier("settings.notifications.coverage")
        }
        .onAppear(perform: notifications.refreshPermission)
    }

    private func toggle(_ on: Bool) {
        let prefs = notifications.prefs
        guard on else {
            refused = false
            prefs.setEnabled(false)
            return
        }
        switch notifications.permission {
        case .allowed:
            refused = false
            prefs.setEnabled(true)
        case .notAsked:
            // Asked here, when they're wanted, not at launch.
            Task {
                let granted = await notifications.requestPermission()
                refused = !granted
                prefs.setEnabled(granted)
            }
        case .denied:
            refused = true
            prefs.setEnabled(false)
            openSystemSettings()
        }
    }

    private func openSystemSettings() {
        if let url = URL(string: UIApplication.openNotificationSettingsURLString) { openURL(url) }
    }
}

private struct ToggleRow: View {
    let title: String
    let subtitle: String
    let isOn: Bool
    let id: String
    var icon: String?
    let onChange: (Bool) -> Void

    var body: some View {
        Toggle(isOn: Binding(get: { isOn }, set: onChange)) {
            HStack(spacing: 12) {
                if let icon { IconTile(systemName: icon) }
                VStack(alignment: .leading, spacing: 2) {
                    Text(title).font(.body.weight(.medium)).foregroundStyle(HalColors.text)
                    Text(subtitle)
                        .font(.footnote)
                        .foregroundStyle(HalColors.textMuted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        .tint(HalColors.accent)
        .padding(.horizontal, 14)
        .padding(.vertical, 11)
        .frame(minHeight: 56)
        .accessibilityIdentifier(id)
    }
}
