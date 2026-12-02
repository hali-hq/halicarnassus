package com.halicarnassus.android.ui

import androidx.annotation.DrawableRes
import androidx.annotation.StringRes
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.R
import com.halicarnassus.core.WorktreeStatus

/** Which theme color a worktree mark's icon takes; the branch name itself stays faint. */
enum class WorktreeTone {
    SUCCESS,
    WARNING,
    FAINT;

    fun color(colors: HalColors): Color = when (this) {
        SUCCESS -> colors.success
        WARNING -> colors.warning
        FAINT -> colors.textFaint
    }
}

/**
 * How a thread's worktree branch is marked, matching the desktop's `branch_mark`: merged
 * branches get the merge icon in green, unmerged ones the branch icon in amber, fresh (or
 * not yet probed) ones the branch icon in the faint text color. [label] is what TalkBack
 * reads before the branch name; null when there's no status to tell.
 */
data class WorktreeMark(
    @DrawableRes val icon: Int,
    val tone: WorktreeTone,
    @StringRes val label: Int?,
)

fun worktreeMark(status: WorktreeStatus?): WorktreeMark = when (status) {
    WorktreeStatus.MERGED -> WorktreeMark(R.drawable.ic_git_merge, WorktreeTone.SUCCESS, R.string.worktree_merged)
    WorktreeStatus.UNMERGED -> WorktreeMark(R.drawable.ic_git_branch, WorktreeTone.WARNING, R.string.worktree_unmerged)
    WorktreeStatus.FRESH -> WorktreeMark(R.drawable.ic_git_branch, WorktreeTone.FAINT, R.string.worktree_fresh)
    null -> WorktreeMark(R.drawable.ic_git_branch, WorktreeTone.FAINT, null)
}

/**
 * A worktree's branch name after its status icon. Only the icon is tinted; the name
 * truncates while the icon keeps its size. TalkBack reads "<status>, <branch>" as part of
 * whatever merges it (a clickable row); a caller with no merging parent passes
 * `Modifier.semantics(mergeDescendants = true) {}` to make the pair one stop.
 */
@Composable
fun WorktreeBranch(
    branch: String,
    status: WorktreeStatus?,
    style: TextStyle,
    modifier: Modifier = Modifier,
    iconSize: Dp = 12.dp,
) {
    val colors = HalTheme.colors
    val mark = worktreeMark(status)
    Row(
        modifier,
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Icon(
            painterResource(mark.icon),
            contentDescription = mark.label?.let { stringResource(it) },
            modifier = Modifier.requiredSize(iconSize),
            tint = mark.tone.color(colors),
        )
        Text(
            branch,
            style = style,
            color = colors.textFaint,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f, fill = false),
        )
    }
}
