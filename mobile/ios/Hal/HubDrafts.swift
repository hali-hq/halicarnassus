import SwiftUI

/// The new-thread drafts a project's Threads tab lists above its threads:
/// none while filtering to active threads (a draft isn't running), else
/// those whose text matches `query`, newest first.
func hubDraftRows(_ drafts: [NewThreadDraft], query: String, activeOnly: Bool) -> [NewThreadDraft] {
    if activeOnly { return [] }
    let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
    return drafts.filter { q.isEmpty || $0.text.localizedCaseInsensitiveContains(q) }
        .sorted { $0.updatedAt > $1.updatedAt }
}

/// A draft's first non-blank line, trimmed, for a one-line preview.
func draftPreview(_ text: String) -> String {
    text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
        .map { $0.trimmingCharacters(in: .whitespaces) }
        .first { !$0.isEmpty } ?? ""
}

/// `project`'s new-thread drafts on `machine`'s Mac, as rows at the top of
/// its threads: tap to carry on writing, × to throw it away.
struct HubDraftRows: View {
    let machine: Machine
    let project: String
    let query: String
    let activeOnly: Bool
    let onOpen: (String) -> Void
    /// The draft just thrown away, for Undo.
    @State private var discarded: NewThreadDraft?

    var body: some View {
        if let discarded {
            HStack(spacing: 12) {
                Text(Strings.draftDiscarded)
                    .font(.subheadline)
                    .foregroundStyle(HalColors.textMuted)
                Spacer()
                Button {
                    Haptics.click()
                    DraftStore.shared.setNewThreadDraft(discarded, revive: true)
                    self.discarded = nil
                } label: {
                    Text(Strings.undo)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(HalColors.accent)
                        .padding(.horizontal, 8)
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("hub.undoDiscard")
            }
            .padding(.leading, 16)
            .padding(.trailing, 8)
            .frame(minHeight: 48)
            .background(HalColors.surfaceOpaque)
            .task(id: discarded.id) {
                try? await Task.sleep(for: .seconds(6))
                if !Task.isCancelled { self.discarded = nil }
            }
            HalDivider()
        }
        let drafts = hubDraftRows(
            DraftStore.shared.newThreadDrafts(hostId: machine.hostId, project: project), query: query,
            activeOnly: activeOnly)
        ForEach(drafts, id: \.id) { draft in
            HStack(alignment: .top, spacing: 12) {
                Button {
                    Haptics.click()
                    onOpen(draft.id)
                } label: {
                    HStack(alignment: .top, spacing: 12) {
                        Image(systemName: "square.and.pencil")
                            .font(.system(size: 16))
                            .foregroundStyle(HalColors.accent)
                            .padding(.top, 2)
                        VStack(alignment: .leading, spacing: 4) {
                            HStack(alignment: .firstTextBaseline, spacing: 10) {
                                Text(draftPreview(draft.text))
                                    .font(.body.weight(.medium))
                                    .foregroundStyle(HalColors.text)
                                    .lineLimit(2)
                                    .multilineTextAlignment(.leading)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                Text(shortRelativeTime(draft.updatedAt / 1000))
                                    .font(.caption)
                                    .foregroundStyle(HalColors.textFaint)
                            }
                            HStack(spacing: 6) {
                                HalPill(text: Strings.draft, fg: HalColors.accent, bg: HalColors.accentSoft)
                                Text(Strings.draftNewThread)
                                    .font(.footnote)
                                    .foregroundStyle(HalColors.textFaint)
                                    .lineLimit(1)
                            }
                        }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier("hub.draft")
                Button {
                    Haptics.reject()
                    discarded = DraftStore.shared.deleteNewThreadDraft(draft.id)
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(HalColors.textMuted)
                        .frame(width: 44, height: 44)
                }
                .accessibilityLabel(Strings.discardDraft)
                .accessibilityIdentifier("hub.discardDraft")
            }
            .padding(.leading, 16)
            .padding(.trailing, 4)
            .padding(.vertical, 8)
            .frame(minHeight: 64)
            HalDivider()
        }
    }
}
