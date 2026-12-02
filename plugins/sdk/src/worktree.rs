//! How a thread's worktree branch is marked: the icon and its color say how
//! the branch stands against the repository's default branch
//! ([`WorktreeStatus`]), while the branch's name stays quiet beside it.

use crate::WorktreeStatus;

/// The icon to draw beside a worktree's branch name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BranchMark {
    /// `git-merge` once merged, else `git-branch`.
    pub icon: &'static str,
    /// Its color: a theme token.
    pub color: &'static str,
    /// What it means, for a tooltip.
    pub tooltip: &'static str,
}

/// The mark for a worktree in `status` (`None`: not known yet, or not
/// knowable, which looks as a fresh one does).
pub fn branch_mark(status: Option<WorktreeStatus>) -> BranchMark {
    match status {
        Some(WorktreeStatus::Merged) => BranchMark {
            icon: "git-merge",
            color: "success",
            tooltip: "Merged into the default branch",
        },
        Some(WorktreeStatus::Unmerged) => BranchMark {
            icon: "git-branch",
            color: "warning",
            tooltip: "Unmerged commits or uncommitted changes",
        },
        Some(WorktreeStatus::Fresh) => BranchMark {
            icon: "git-branch",
            color: "text-faint",
            tooltip: "Fresh worktree, no commits yet",
        },
        None => BranchMark { icon: "git-branch", color: "text-faint", tooltip: "Worktree branch" },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_merged_shows_the_merge_icon_and_unknown_stays_quiet() {
        assert_eq!(branch_mark(Some(WorktreeStatus::Merged)).icon, "git-merge");
        assert_eq!(branch_mark(Some(WorktreeStatus::Merged)).color, "success");
        assert_eq!(branch_mark(Some(WorktreeStatus::Unmerged)).color, "warning");
        let fresh = branch_mark(Some(WorktreeStatus::Fresh));
        let unknown = branch_mark(None);
        assert_eq!((fresh.icon, fresh.color), (unknown.icon, unknown.color));
    }
}
