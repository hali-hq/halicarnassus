import SwiftUI
import UIKit

/// Pairing: scan the QR code the Mac's Settings show with the camera, or
/// paste its text (Android's `PairScreen`). Nothing outside the app can
/// start a pairing.
struct PairView: View {
    let hub: Hub
    /// The first pairing (there's no Settings yet): Appearance from here.
    /// Otherwise another Mac, from the drawer.
    var firstPairing = false
    @Environment(AppIconStore.self) private var icons
    /// Not saved with the scene's state: it holds the pairing code.
    @State private var link = ""
    /// The pasteboard's change count when the text (probably) came from it.
    @State private var pastedFrom: Int?
    @State private var scanning = false
    @State private var scanError: String?
    @State private var showAppearance = false

    private var parsed: PairingInfo? { pairingInfo(fromText: link) }

    var body: some View {
        // Centred when it fits; scrolling when it doesn't (large text, a small phone).
        GeometryReader { proxy in
            ScrollView {
                content
                    .frame(maxWidth: 480)
                    .padding(.horizontal, 24)
                    .padding(.vertical, 32)
                    .frame(maxWidth: .infinity, minHeight: proxy.size.height)
            }
            .scrollBounceBehavior(.basedOnSize)
        }
        .background(HalCanvas())
        .overlay(alignment: .topTrailing) {
            if firstPairing {
                Button {
                    showAppearance = true
                } label: {
                    Image(systemName: "paintpalette")
                        .font(.system(size: 18))
                        .foregroundStyle(HalColors.textMuted)
                        .frame(width: 44, height: 44)
                }
                .accessibilityLabel(Strings.appearance)
                .accessibilityIdentifier("pair.appearance")
                .padding(8)
            }
        }
        .sheet(isPresented: $showAppearance) { AppearanceSheetHost() }
        .fullScreenCover(isPresented: $scanning) {
            QRScannerScreen { text in
                scanning = false
                if let info = pairingInfo(fromText: text) {
                    scanError = nil
                    link = ""
                    hub.pair(info)
                } else {
                    scanError = Strings.scanFailed
                }
            } onFailed: { problem in
                scanning = false
                scanError = problem
            } onCancel: {
                scanning = false
            }
        }
    }

    private var content: some View {
        VStack(spacing: 14) {
            ZStack {
                // The app's icon over a soft sand glow, as Android's.
                RadialGradient(
                    colors: [HalColors.accent.opacity(0.22), .clear], center: .center, startRadius: 0,
                    endRadius: 90
                )
                .frame(width: 180, height: 180)
                HalAppIconArtwork(icon: icons.icon, size: 92)
            }
            .frame(height: 150)
            .accessibilityHidden(true)
            Text(firstPairing ? Strings.pairTitle : Strings.addMac)
                .font(.title.bold())
                .foregroundStyle(HalColors.text)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
            Text(bodyText)
                .font(.callout)
                .foregroundStyle(HalColors.textMuted)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
            if let pairer = hub.pairer {
                PairingStatus(
                    host: pairer.pairingWith.map(label) ?? "",
                    connection: pairer.connection,
                    onConfirm: hub.confirmPairing,
                    onCancel: hub.cancelPairing)
            } else {
                pasteForm
            }
        }
    }

    private var bodyText: String {
        switch (firstPairing, QRScanner.offered) {
        case (true, true): Strings.pairBodyScan
        case (true, false): Strings.pairBody
        case (false, true): Strings.addMacBodyScan
        case (false, false): Strings.addMacBody
        }
    }

    @ViewBuilder private var pasteForm: some View {
        let parsed = parsed
        let isError = !link.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && parsed == nil
        let field = RoundedRectangle(cornerRadius: HalRadii.control, style: .continuous)
        // Only where there's a camera to scan with (not the Simulator).
        if QRScanner.offered {
            Button {
                scanError = nil
                Task {
                    // The camera is asked for here, the first time.
                    if let problem = await QRScanner.prepare() {
                        scanError = problem
                    } else {
                        scanning = true
                    }
                }
            } label: {
                Label(Strings.scanCode, systemImage: "qrcode.viewfinder")
            }
            .buttonStyle(.halPrimary)
            .accessibilityIdentifier("pair.scan")
            if let scanError {
                Text(scanError)
                    .font(.footnote)
                    .foregroundStyle(HalColors.danger)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                TextField(
                    Strings.pasteLabel, text: $link,
                    prompt: Text(Strings.pasteLabel).foregroundStyle(HalColors.textFaint)
                )
                .font(.body.monospaced())
                .foregroundStyle(HalColors.text)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .keyboardType(.asciiCapable)
                .submitLabel(.go)
                .onSubmit { if let parsed { pair(parsed) } }
                .accessibilityIdentifier("pair.link")
                .onChange(of: link) { old, new in
                    // Several characters at once: a long-press or ⌘V paste,
                    // most likely. Reading the pasteboard to be sure would ask
                    // the user to allow it, so go by its change count: it's
                    // cleared after pairing only if nothing was copied since.
                    // (Keyboard suggestions insert several too; clearing the
                    // pasteboard then is the cost.)
                    if new.count > old.count + 1 {
                        pastedFrom = UIPasteboard.general.changeCount
                    }
                }
                // The system's paste button: no "allow paste" prompt.
                PasteButton(payloadType: String.self) { texts in
                    guard let text = texts.first else { return }
                    Task { @MainActor in
                        link = text.trimmingCharacters(in: .whitespacesAndNewlines)
                        pastedFrom = UIPasteboard.general.changeCount
                    }
                }
                .labelStyle(.iconOnly)
                .buttonBorderShape(.roundedRectangle(radius: HalRadii.item))
                .tint(HalColors.surfaceHover)
                .foregroundStyle(HalColors.text)
            }
            .padding(.leading, 12)
            .padding(.trailing, 4)
            .frame(minHeight: 48)
            .background(HalColors.surface, in: field)
            .overlay(field.strokeBorder(isError ? HalColors.danger : HalColors.border, lineWidth: 1))
            if isError {
                Text(Strings.notALink)
                    .font(.footnote)
                    .foregroundStyle(HalColors.danger)
                    .padding(.horizontal, 4)
                    .accessibilityIdentifier("pair.error")
            }
        }
        Button(Strings.pairAction) {
            if let parsed { pair(parsed) }
        }
        .buttonStyle(.halPrimary)
        .disabled(parsed == nil)
        .accessibilityIdentifier("pair.submit")
    }

    private func pair(_ info: PairingInfo) {
        // The code is spent once used: if it came from the pasteboard, don't
        // leave it there (unless something else was copied since).
        if let pastedFrom, pastedFrom == UIPasteboard.general.changeCount {
            UIPasteboard.general.items = []
        }
        pastedFrom = nil
        // The code is spent once tried: don't leave it to be tried again.
        link = ""
        hub.pair(info)
    }

    private func label(_ info: PairingInfo) -> String {
        info.paths.lan ?? info.paths.tailnet ?? info.paths.macId
    }
}

/// A quiet text button with a 44-point target: Cancel, Paste a new code.
private struct QuietButton: View {
    let title: String
    let tint: Color
    var id: String?
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Text(title)
                .font(.body.weight(.medium))
                .foregroundStyle(tint)
                .padding(.horizontal, 8)
                .frame(minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(id ?? "")
        .frame(maxWidth: .infinity, alignment: .trailing)
    }
}

/// A pairing under way: the codes to compare, then waiting for the Mac.
private struct PairingStatus: View {
    let host: String
    let connection: ConnectionState
    let onConfirm: (Bool) -> Void
    let onCancel: () -> Void

    var body: some View {
        if case .pairing(let code, let confirmed) = connection {
            ConfirmCode(code: code, confirmed: confirmed, onConfirm: onConfirm, onCancel: onCancel)
        } else {
            status
        }
    }

    @ViewBuilder private var status: some View {
        let refused: String? = if case .refused(let message) = connection { message } else { nil }
        let problem: String? =
            switch connection {
            case .refused(let message): message
            case .waiting(_, _, let error, _): error
            case .unreachable(let reason): reason
            default: nil
            }
        let card = RoundedRectangle(cornerRadius: HalRadii.menu, style: .continuous)
        VStack(alignment: .leading, spacing: 12) {
            if refused == nil {
                ProgressView().tint(HalColors.textMuted).frame(maxWidth: .infinity)
            }
            Text(refused != nil ? Strings.refused(host) : Strings.pairing(host))
                .font(.headline)
                .foregroundStyle(HalColors.text)
                .accessibilityIdentifier("pair.status")
            if let problem {
                Text(problem).foregroundStyle(HalColors.textMuted).accessibilityIdentifier("pair.problem")
            }
            if let refused, !refused.contains("new code") {
                Text(Strings.newCode).foregroundStyle(HalColors.textMuted)
            }
            QuietButton(
                title: refused != nil ? (QRScanner.offered ? Strings.scanNew : Strings.pasteNew) : Strings.cancel,
                tint: refused != nil ? HalColors.danger : HalColors.textMuted, id: "pair.cancel", action: onCancel
            )
        }
        .padding(16)
        .background(refused != nil ? HalColors.dangerCardBg : HalColors.surface, in: card)
        .overlay(card.strokeBorder(refused != nil ? HalColors.danger.opacity(0.35) : HalColors.border, lineWidth: 1))
    }
}

/// Numeric comparison: the user checks the Mac shows the same digits and
/// says so here (the phone takes the Mac's welcome only then) and clicks
/// Allow there.
private struct ConfirmCode: View {
    let code: String
    let confirmed: Bool
    let onConfirm: (Bool) -> Void
    let onCancel: () -> Void

    var body: some View {
        let card = RoundedRectangle(cornerRadius: HalRadii.menu, style: .continuous)
        VStack(spacing: 12) {
            Text(Strings.confirmTitle).font(.headline).foregroundStyle(HalColors.text)
            Text(code)
                .font(.system(size: 44, weight: .regular, design: .monospaced))
                .foregroundStyle(HalColors.text)
                .minimumScaleFactor(0.6)
                .lineLimit(1)
                // Read out digit by digit, a pause between groups ("1 2 3, 4 5 6").
                .accessibilityLabel(
                    code.split(separator: " ").map { $0.map(String.init).joined(separator: " ") }
                        .joined(separator: ", "))
                .accessibilityIdentifier("pair.code")
            Text(confirmed ? Strings.confirmWaiting : Strings.confirmBody)
                .font(.callout)
                .foregroundStyle(HalColors.textMuted)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
            if confirmed {
                ProgressView().tint(HalColors.textMuted)
                QuietButton(title: Strings.cancel, tint: HalColors.textMuted, action: onCancel)
            } else {
                Button(Strings.codesMatch) { onConfirm(true) }
                    .buttonStyle(.halPrimary)
                    .accessibilityIdentifier("pair.match")
                Button(Strings.codesDiffer) { onConfirm(false) }
                    .buttonStyle(.halSecondary)
                    .accessibilityIdentifier("pair.differ")
            }
        }
        .padding(20)
        .frame(maxWidth: .infinity)
        .background(HalColors.surface, in: card)
        .overlay(card.strokeBorder(HalColors.accent.opacity(0.45), lineWidth: 1))
    }
}

/// The Appearance sheet with the app's stores, from the environment.
private struct AppearanceSheetHost: View {
    @Environment(AppearanceStore.self) private var appearance
    @Environment(AppIconStore.self) private var icons

    var body: some View {
        AppearanceSheet(appearance: appearance, icons: icons)
    }
}
