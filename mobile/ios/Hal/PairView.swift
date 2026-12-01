import SwiftUI
import UIKit

/// Pairing: paste the text of the pairing code the Mac's Settings show
/// (Android's `PairScreen`, paste path; scanning the QR code comes later).
/// Nothing outside the app can start a pairing.
struct PairView: View {
    let model: AppModel
    /// Not saved with the scene's state: it holds the pairing code.
    @State private var link = ""
    /// The pasteboard's change count when the text (probably) came from it.
    @State private var pastedFrom: Int?

    private var parsed: PairingInfo? {
        #if DEBUG
            // Debug builds also take a test host on loopback or off the tailnet.
            let anyHost = true
        #else
            let anyHost = false
        #endif
        return parsePairingLink(text: link, anyHost: anyHost)
    }

    var body: some View {
        ScrollView {
            VStack(spacing: 14) {
                Text(Strings.pairTitle)
                    .font(.title.bold())
                    .multilineTextAlignment(.center)
                Text(Strings.pairBody)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                if let pairer = model.pairer {
                    PairingStatus(
                        host: pairer.pairingWith.map(label) ?? "",
                        connection: pairer.connection,
                        onConfirm: model.confirmPairing,
                        onCancel: model.cancelPairing)
                } else {
                    pasteForm
                }
            }
            .frame(maxWidth: 480)
            .padding(.horizontal, 24)
            .padding(.vertical, 32)
            .frame(maxWidth: .infinity)
        }
    }

    @ViewBuilder private var pasteForm: some View {
        let parsed = parsed
        let isError = !link.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && parsed == nil
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                TextField(Strings.pasteLabel, text: $link)
                    .font(.body.monospaced())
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
                .buttonBorderShape(.capsule)
            }
            .padding(.leading, 12)
            .padding(.trailing, 4)
            .frame(minHeight: 48)
            .background(
                RoundedRectangle(cornerRadius: 10)
                    .strokeBorder(isError ? Color.red : Color.secondary.opacity(0.4)))
            if isError {
                Text(Strings.notALink)
                    .font(.footnote)
                    .foregroundStyle(.red)
                    .padding(.horizontal, 4)
                    .accessibilityIdentifier("pair.error")
            }
        }
        Button {
            if let parsed { pair(parsed) }
        } label: {
            Text(Strings.pairAction).frame(maxWidth: .infinity, minHeight: 36)
        }
        .buttonStyle(.borderedProminent)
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
        model.pair(info)
    }

    private func label(_ info: PairingInfo) -> String {
        info.paths.lan ?? info.paths.tailnet ?? info.paths.macId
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
        VStack(alignment: .leading, spacing: 12) {
            if refused == nil {
                ProgressView().frame(maxWidth: .infinity)
            }
            Text(refused != nil ? Strings.refused(host) : Strings.pairing(host))
                .font(.headline)
                .accessibilityIdentifier("pair.status")
            if let problem {
                Text(problem).foregroundStyle(.secondary).accessibilityIdentifier("pair.problem")
            }
            if let refused, !refused.contains("new code") {
                Text(Strings.newCode).foregroundStyle(.secondary)
            }
            Button(refused != nil ? Strings.pasteNew : Strings.cancel, action: onCancel)
                .frame(maxWidth: .infinity, alignment: .trailing)
                .tint(refused != nil ? .red : .secondary)
                .accessibilityIdentifier("pair.cancel")
        }
        .padding(16)
        .background(RoundedRectangle(cornerRadius: 14).strokeBorder(Color.secondary.opacity(0.3)))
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
        VStack(spacing: 12) {
            Text(Strings.confirmTitle).font(.headline)
            Text(code)
                .font(.system(size: 44, weight: .regular, design: .monospaced))
                // Read out digit by digit, a pause between groups ("1 2 3, 4 5 6").
                .accessibilityLabel(
                    code.split(separator: " ").map { $0.map(String.init).joined(separator: " ") }
                        .joined(separator: ", "))
                .accessibilityIdentifier("pair.code")
            Text(confirmed ? Strings.confirmWaiting : Strings.confirmBody)
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            if confirmed {
                ProgressView()
                Button(Strings.cancel, action: onCancel)
                    .frame(maxWidth: .infinity, alignment: .trailing)
                    .tint(.secondary)
            } else {
                Button {
                    onConfirm(true)
                } label: {
                    Text(Strings.codesMatch).frame(maxWidth: .infinity, minHeight: 36)
                }
                .buttonStyle(.borderedProminent)
                .accessibilityIdentifier("pair.match")
                Button {
                    onConfirm(false)
                } label: {
                    Text(Strings.codesDiffer).frame(maxWidth: .infinity, minHeight: 36)
                }
                .buttonStyle(.bordered)
                .accessibilityIdentifier("pair.differ")
            }
        }
        .padding(20)
        .frame(maxWidth: .infinity)
        .background(RoundedRectangle(cornerRadius: 14).strokeBorder(Color.accentColor.opacity(0.45)))
    }
}
