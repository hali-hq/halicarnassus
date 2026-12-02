import SwiftUI

/// How a worktree branch's icon looks: the merge arrow in green once its
/// commits are in the default branch, the branch arrow in amber while it has
/// work the default branch lacks, faint otherwise. Only the icon is colored;
/// the branch name beside it stays faint, as in the desktop's thread list.
struct WorktreeStyle: Equatable {
    let symbol: String
    let tint: Color
    /// What VoiceOver reads before the branch name; `nil` when the state is
    /// unknown, so the icon is hidden and only the branch is read.
    let label: String?

    init(_ status: WorktreeStatus?) {
        switch status {
        case .merged:
            symbol = "arrow.triangle.merge"
            tint = HalColors.success
            label = Strings.worktreeMerged
        case .unmerged:
            symbol = "arrow.triangle.branch"
            tint = HalColors.warning
            label = Strings.worktreeUnmerged
        case .fresh:
            symbol = "arrow.triangle.branch"
            tint = HalColors.textFaint
            label = Strings.worktreeFresh
        case nil:
            symbol = "arrow.triangle.branch"
            tint = HalColors.textFaint
            label = nil
        }
    }
}

/// The branch icon in a worktree's state, sized by the caller's font.
struct WorktreeIcon: View {
    let status: WorktreeStatus?

    var body: some View {
        let style = WorktreeStyle(status)
        let icon = Image(systemName: style.symbol)
            .foregroundStyle(style.tint)
            .fixedSize()
        if let label = style.label {
            icon.accessibilityLabel(Text(label))
        } else {
            icon.accessibilityHidden(true)
        }
    }
}
