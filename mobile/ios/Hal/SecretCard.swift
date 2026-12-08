import SwiftUI

extension Strings {
    static let secretRequestedLabel = String(localized: "Secret requested")
    static let secretPasteHint = String(localized: "Paste the secret")
    static let secretDecline = String(localized: "Decline")
    static let secretSubmit = String(localized: "Submit")
    static func secretFieldLabel(_ name: String) -> String {
        String(localized: "Secret value for \(name)")
    }
    static let secretPasteFirst = String(localized: "Paste the secret first, or decline.")
}

/// A secret the thread's agent asked for (`hal secret ask`): its name and
/// why, a secure field, Decline and Submit, styled as `QuestionCard`
/// (Android's `SecretCard`). The field has no autocorrect and no saved
/// draft; its text is cleared on submit, decline and when the card leaves.
struct SecretCard: View {
    let request: SecretRequestInfo
    /// Answer with the value, or nil to decline; gives the error, if any.
    let onAnswer: (String?) async -> String?
    @State private var value = ""
    @State private var busy = false
    @State private var error: String?
    @FocusState private var focused: Bool
    /// The shield's tile, growing with the text size.
    @ScaledMetric(relativeTo: .subheadline) private var tile: CGFloat = 26

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "lock.shield")
                    .font(.subheadline)
                    .foregroundStyle(HalColors.accent)
                    .frame(width: tile, height: tile)
                    .background(HalColors.accent.opacity(0.14), in: RoundedRectangle(cornerRadius: 6))
                    .overlay(RoundedRectangle(cornerRadius: 6).stroke(HalColors.accent.opacity(0.25)))
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text(Strings.secretRequestedLabel)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(HalColors.accent)
                    Text(request.name)
                        .font(.subheadline.monospaced().weight(.semibold))
                        .foregroundStyle(HalColors.text)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityElement(children: .combine)
            }
            Text(request.why)
                .font(.footnote)
                .foregroundStyle(HalColors.textMuted)
            SecureField(Strings.secretPasteHint, text: $value)
                .font(.callout)
                .foregroundStyle(HalColors.text)
                .tint(HalColors.accent)
                .autocorrectionDisabled()
                .textInputAutocapitalization(.never)
                .submitLabel(.done)
                .focused($focused)
                .onSubmit { answer(give: true) }
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                .frame(minHeight: 44)
                .background(HalColors.appBg, in: RoundedRectangle(cornerRadius: HalRadii.control))
                .overlay(
                    RoundedRectangle(cornerRadius: HalRadii.control)
                        .stroke(focused ? HalColors.accent.opacity(0.6) : HalColors.borderStrong)
                )
                .accessibilityLabel(Strings.secretFieldLabel(request.name))
                .accessibilityIdentifier("secret.field")
            if let error {
                Label(error, systemImage: "exclamationmark.circle")
                    .font(.footnote)
                    .foregroundStyle(HalColors.danger)
            }
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    Spacer(minLength: 0)
                    buttons
                }
                VStack(alignment: .trailing, spacing: 6) { buttons }
                    .frame(maxWidth: .infinity, alignment: .trailing)
            }
        }
        .padding(12)
        .background(HalColors.accentCardBg, in: RoundedRectangle(cornerRadius: HalRadii.menu))
        .overlay(RoundedRectangle(cornerRadius: HalRadii.menu).stroke(HalColors.accent.opacity(0.4)))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("transcript.secret")
        .onDisappear { value = "" }
    }

    @ViewBuilder private var buttons: some View {
        let shape = RoundedRectangle(cornerRadius: HalRadii.control, style: .continuous)
        Button {
            answer(give: false)
        } label: {
            Text(Strings.secretDecline)
                .font(.subheadline)
                .foregroundStyle(HalColors.textMuted)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .frame(minHeight: 44)
                .contentShape(shape)
        }
        .buttonStyle(.plain)
        .disabled(busy)
        .accessibilityIdentifier("secret.decline")
        Button {
            answer(give: true)
        } label: {
            Text(Strings.secretSubmit)
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(busy ? HalColors.textFaint : HalColors.onAccent)
                .padding(.horizontal, 16)
                .padding(.vertical, 8)
                .frame(minHeight: 44)
                .background(busy ? .clear : HalColors.accent, in: shape)
                .overlay(shape.strokeBorder(busy ? HalColors.border : .clear, lineWidth: 1))
                .contentShape(shape)
        }
        .buttonStyle(.plain)
        .disabled(busy)
        .accessibilityIdentifier("secret.submit")
    }

    private func answer(give: Bool) {
        guard !busy else { return }
        let given = give ? value : nil
        if given == "" {
            error = Strings.secretPasteFirst
            return
        }
        if give { Haptics.confirm() } else { Haptics.reject() }
        value = ""
        busy = true
        error = nil
        focused = false
        Task {
            let failed = await onAnswer(given)
            busy = false
            error = failed
        }
    }
}
