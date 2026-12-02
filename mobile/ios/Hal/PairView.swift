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
        // Dedicated top bar row for Appearance when first pairing so scrolled
        // content (especially at AXXXL / iPhone SE) never collides behind it.
        VStack(spacing: 0) {
            if firstPairing {
                HStack {
                    Spacer()
                    Button {
                        Haptics.click()
                        showAppearance = true
                    } label: {
                        Image(systemName: "paintpalette")
                            .font(.system(size: 18))
                            .foregroundStyle(HalColors.textMuted)
                            .frame(width: 44, height: 44)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(Strings.appearance)
                    .accessibilityIdentifier("pair.appearance")
                }
                .padding(.horizontal, 8)
                .padding(.top, 4)
            }
            // Centred when it fits; scrolling when it doesn't (large text, a small phone).
            GeometryReader { proxy in
                ScrollView {
                    content
                        .frame(maxWidth: 480)
                        .padding(.horizontal, 24)
                        .padding(.top, firstPairing ? 8 : 32)
                        .padding(.bottom, 32)
                        .frame(maxWidth: .infinity, minHeight: proxy.size.height)
                }
                .scrollBounceBehavior(.basedOnSize)
            }
        }
        .background(HalCanvas())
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
                Haptics.click()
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
                // The system's UIPasteControl with explicit resolved theme colors:
                // no "allow paste" prompt, and WCAG AA contrast in every theme.
                HalPasteControl { text in
                    Haptics.click()
                    link = text.trimmingCharacters(in: .whitespacesAndNewlines)
                    pastedFrom = UIPasteboard.general.changeCount
                }
                .frame(width: 44, height: 44)
            }
            .padding(.leading, 12)
            .padding(.trailing, 3)
            .padding(.vertical, 3)
            .frame(minHeight: 50)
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
            if let parsed {
                Haptics.confirm()
                pair(parsed)
            }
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
        Button {
            Haptics.click()
            action()
        } label: {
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
                PulsingDot(size: 10, color: HalColors.textMuted)
                    .frame(width: 10, height: 10)
                    .frame(maxWidth: .infinity)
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
                PulsingDot(size: 10, color: HalColors.textMuted)
                    .frame(width: 10, height: 10)
                QuietButton(title: Strings.cancel, tint: HalColors.textMuted, action: onCancel)
            } else {
                Button(Strings.codesMatch) {
                    Haptics.confirm()
                    onConfirm(true)
                }
                .buttonStyle(.halPrimary)
                .accessibilityIdentifier("pair.match")
                Button(Strings.codesDiffer) {
                    Haptics.reject()
                    onConfirm(false)
                }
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

/// Wraps UIKit's `UIPasteControl` so the icon-only paste button gets explicit
/// resolved foreground/background theme colors (SwiftUI's `PasteButton`
/// ignores `.foregroundStyle` and draws white on `.tint`) while still
/// avoiding iOS's "Allow Paste" prompt.
private struct HalPasteControl: UIViewRepresentable {
    let onPaste: (String) -> Void

    func makeUIView(context: Context) -> Container {
        Container(onPaste: onPaste)
    }

    func updateUIView(_ view: Container, context: Context) {
        view.onPaste = onPaste
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: Container, context: Context) -> CGSize? {
        CGSize(width: 44, height: 44)
    }

    /// `UIView` (a `UIResponder` in the active window's responder chain) acts
    /// directly as `UIPasteControl.target` so UIKit routes `canPaste` and
    /// `paste(itemProviders:)` reliably on iOS 18–27.
    final class Container: UIView {
        var onPaste: (String) -> Void
        private var control: UIPasteControl?
        private var applied: (fg: UIColor, bg: UIColor)?

        init(onPaste: @escaping (String) -> Void) {
            self.onPaste = onPaste
            super.init(frame: .zero)
            pasteConfiguration = UIPasteConfiguration(forAccepting: NSString.self)
            // Keep the icon-only paste glyph within the 44x44 button at
            // accessibility text sizes (an oversized glyph makes UIPasteControl
            // draw blank).
            maximumContentSizeCategory = .large
            rebuildIfNeeded()
            registerForTraitChanges([UITraitUserInterfaceStyle.self, HalVariantTrait.self]) { (self: Container, _) in
                self.rebuildIfNeeded()
            }
        }

        required init?(coder: NSCoder) { fatalError("not from a nib") }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if window != nil { rebuildIfNeeded() }
        }

        override func canPaste(_ itemProviders: [NSItemProvider]) -> Bool {
            itemProviders.contains { $0.canLoadObject(ofClass: NSString.self) }
        }

        override func paste(itemProviders: [NSItemProvider]) {
            guard let provider = itemProviders.first(where: { $0.canLoadObject(ofClass: NSString.self) }) else {
                return
            }
            _ = provider.loadObject(ofClass: NSString.self) { [weak self] object, _ in
                guard let text = object as? String else { return }
                Task { @MainActor [weak self] in self?.onPaste(text) }
            }
        }

        private func rebuildIfNeeded() {
            let fg = UIColor(HalColors.text).resolvedColor(with: traitCollection)
            let bg = UIColor(HalColors.surfaceHoverOpaque).resolvedColor(with: traitCollection)
            if let applied, applied.fg == fg, applied.bg == bg { return }
            applied = (fg, bg)
            control?.removeFromSuperview()
            let config = UIPasteControl.Configuration()
            config.displayMode = .iconOnly
            config.cornerStyle = .medium
            config.baseForegroundColor = fg
            config.baseBackgroundColor = bg
            let next = UIPasteControl(configuration: config)
            next.maximumContentSizeCategory = .large
            next.target = self
            next.accessibilityIdentifier = "pair.paste"
            next.translatesAutoresizingMaskIntoConstraints = false
            addSubview(next)
            NSLayoutConstraint.activate([
                next.leadingAnchor.constraint(equalTo: leadingAnchor),
                next.trailingAnchor.constraint(equalTo: trailingAnchor),
                next.topAnchor.constraint(equalTo: topAnchor),
                next.bottomAnchor.constraint(equalTo: bottomAnchor),
            ])
            control = next
        }
    }
}
