package com.halicarnassus.android.ui

import com.halicarnassus.android.R
import com.halicarnassus.core.WorktreeStatus
import org.junit.Assert.assertEquals
import org.junit.Test

class WorktreeMarkTest {
    @Test
    fun mergedBranchesGetTheGreenMergeIcon() {
        assertEquals(
            WorktreeMark(R.drawable.ic_git_merge, WorktreeTone.SUCCESS, R.string.worktree_merged),
            worktreeMark(WorktreeStatus.MERGED),
        )
    }

    @Test
    fun unmergedBranchesGetTheAmberBranchIcon() {
        assertEquals(
            WorktreeMark(R.drawable.ic_git_branch, WorktreeTone.WARNING, R.string.worktree_unmerged),
            worktreeMark(WorktreeStatus.UNMERGED),
        )
    }

    @Test
    fun freshBranchesStayFaintButSaySo() {
        assertEquals(
            WorktreeMark(R.drawable.ic_git_branch, WorktreeTone.FAINT, R.string.worktree_fresh),
            worktreeMark(WorktreeStatus.FRESH),
        )
    }

    @Test
    fun anUnknownStatusIsAPlainFaintBranch() {
        assertEquals(WorktreeMark(R.drawable.ic_git_branch, WorktreeTone.FAINT, null), worktreeMark(null))
    }

    @Test
    fun tonesUseTheThemesStatusColors() {
        for (palette in listOf(DarkHalColors, LightHalColors)) {
            assertEquals(palette.success, WorktreeTone.SUCCESS.color(palette))
            assertEquals(palette.warning, WorktreeTone.WARNING.color(palette))
            assertEquals(palette.textFaint, WorktreeTone.FAINT.color(palette))
        }
    }
}
