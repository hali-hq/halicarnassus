package com.halicarnassus.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.CallSplit
import androidx.compose.material.icons.automirrored.outlined.HelpOutline
import androidx.compose.material.icons.outlined.ArrowUpward
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.Shield
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.minimumInteractiveComponentSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.ThreadInfo

/** The Mac's Subthreads section (`hal.conversation/subthreads`), a Panels tab beside a conversation. */
internal const val SUBTHREADS_PANEL = "panel:hal.conversation/subthreads"

/**
 * A thread's live subthreads (children, their children…) at a glance, counted
 * as the Mac's header pill counts them: needs input first, then working, then
 * finished but not yet seen (background threads never count as unseen).
 * Thread rows carry it too, as the Mac's sidebar rolls subthreads up.
 */
@Immutable
data class SubthreadCounts(
    val live: Int = 0,
    val needsInput: Int = 0,
    val hasQuestion: Boolean = false,
    val working: Int = 0,
    val unseen: Int = 0,
) {
    /** A subthread is waiting on the user or working: an idle parent shows a mark for it. */
    val hasActivity: Boolean get() = needsInput > 0 || working > 0
}

/** Every listed thread's children, by parent id (a thread that names itself as parent has none). */
internal fun childrenByParent(threads: Collection<ThreadInfo>): Map<String, List<ThreadInfo>> {
    val children = HashMap<String, MutableList<ThreadInfo>>()
    for (t in threads) {
        val parent = t.parent?.takeIf { it.isNotEmpty() && it != t.id } ?: continue
        children.getOrPut(parent) { mutableListOf() }.add(t)
    }
    return children
}

/** [SubthreadCounts] for [threadId] over every listed thread, safe against parent loops. */
internal fun subthreadCounts(threads: Map<String, ThreadInfo>, threadId: String): SubthreadCounts =
    descendantCounts(childrenByParent(threads.values), threadId)

/**
 * [SubthreadCounts] for [threadId] over [children] (from [childrenByParent]):
 * each descendant counts once, and a parent loop stops the walk.
 */
internal fun descendantCounts(children: Map<String, List<ThreadInfo>>, threadId: String): SubthreadCounts {
    var live = 0
    var needsInput = 0
    var hasQuestion = false
    var working = 0
    var unseen = 0
    val seen = hashSetOf(threadId)
    val stack = ArrayDeque(children[threadId].orEmpty())
    while (stack.isNotEmpty()) {
        val t = stack.removeLast()
        if (!seen.add(t.id)) continue
        live++
        when {
            t.needsInput -> {
                needsInput++
                if (t.pendingQuestion) hasQuestion = true
            }
            t.running -> working++
            t.unseen && !t.background -> unseen++
        }
        children[t.id]?.let(stack::addAll)
    }
    return SubthreadCounts(
        live = live,
        needsInput = needsInput,
        hasQuestion = hasQuestion,
        working = working,
        unseen = unseen,
    )
}

/**
 * Whether [threadId]'s Subthreads tab has something to show: it has a parent
 * (live, or not listed: an archived one the tab offers to restore) or a live
 * subthread.
 */
internal fun hasSubthreadFamily(threads: Map<String, ThreadInfo>, threadId: String): Boolean =
    threads[threadId]?.parent?.takeIf { it.isNotEmpty() && it != threadId } != null ||
        threads.values.any { it.parent == threadId && it.id != threadId }

/** The thread's parent id, when it has one that isn't itself. */
internal fun parentThreadId(thread: ThreadInfo?): String? =
    thread?.parent?.takeIf { it.isNotEmpty() && it != thread.id }

/**
 * The header's compact subthreads pill: fork, live count, then amber waiting,
 * blue working or (when neither) green finished counts. Tapping it opens the
 * Subthreads tab.
 */
@Composable
internal fun SubthreadsPill(machine: Machine, counts: SubthreadCounts, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val waiting = counts.needsInput > 0
    val description = buildList {
        add(pluralStringResource(R.plurals.subthreads_pill_cd, counts.live, counts.live))
        if (waiting) add(pluralStringResource(R.plurals.subthreads_pill_needs_input_cd, counts.needsInput, counts.needsInput))
        if (counts.working > 0) add(stringResource(R.string.subthreads_pill_working_cd, counts.working))
        if (!waiting && counts.working == 0 && counts.unseen > 0) {
            add(stringResource(R.string.subthreads_pill_unseen_cd, counts.unseen))
        }
    }.joinToString(", ")
    val click = {
        HalHaptics.click(view)
        onClick()
    }
    Row(
        Modifier
            .minimumInteractiveComponentSize()
            .clearAndSetSemantics {
                contentDescription = description
                role = Role.Button
                onClick { click(); true }
            }
            .height(28.dp)
            .clip(HalTheme.shapes.pill)
            .background(if (waiting) colors.warningSoft else colors.surfaceHover)
            .then(if (waiting) Modifier.border(1.dp, colors.warning.copy(alpha = 0.35f), HalTheme.shapes.pill) else Modifier)
            .clickable(onClick = click)
            .padding(horizontal = 9.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        PanelIcon(machine, "fork", colors.textMuted, 14.dp, fallback = Icons.AutoMirrored.Outlined.CallSplit)
        PillCount(counts.live, colors.text)
        if (waiting) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(3.dp)) {
                Icon(
                    if (counts.hasQuestion) Icons.AutoMirrored.Outlined.HelpOutline else Icons.Outlined.Shield,
                    contentDescription = null,
                    tint = colors.warning,
                    modifier = Modifier.size(13.dp),
                )
                PillCount(counts.needsInput, colors.warning)
            }
        }
        if (counts.working > 0) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(3.dp)) {
                DottedCircleIcon(color = colors.info, size = 13.dp)
                PillCount(counts.working, colors.info)
            }
        }
        if (!waiting && counts.working == 0 && counts.unseen > 0) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(3.dp)) {
                Icon(Icons.Outlined.CheckCircle, contentDescription = null, tint = colors.success, modifier = Modifier.size(13.dp))
                PillCount(counts.unseen, colors.success)
            }
        }
    }
}

@Composable
private fun PillCount(count: Int, color: androidx.compose.ui.graphics.Color) {
    Text(
        count.toString(),
        style = MaterialTheme.typography.labelMedium,
        fontWeight = FontWeight.Medium,
        color = color,
        maxLines = 1,
    )
}

/**
 * "↑ Parent title" at the start of a child thread's header subtitle. A live
 * parent's title opens it. A parent the Mac doesn't list ([title] `null`) is
 * archived or deleted, which the phone can't tell apart: it reads "Parent"
 * and opens the Subthreads tab, which offers to restore an archived one.
 */
@Composable
internal fun ParentLink(title: String?, modifier: Modifier = Modifier, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val unlisted = title == null
    val shown = title?.ifBlank { null } ?: stringResource(if (unlisted) R.string.subthreads_parent_unlisted else R.string.untitled_thread)
    val description = if (unlisted) {
        stringResource(R.string.subthreads_parent_unlisted_cd)
    } else {
        stringResource(R.string.subthreads_parent_cd, shown)
    }
    val click = {
        HalHaptics.click(view)
        onClick()
    }
    Row(
        modifier
            .clearAndSetSemantics {
                contentDescription = description
                role = Role.Button
                onClick { click(); true }
            }
            .clip(HalTheme.shapes.item)
            .clickable(onClick = click),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        Icon(Icons.Outlined.ArrowUpward, contentDescription = null, tint = colors.textMuted, modifier = Modifier.size(13.dp))
        Text(
            shown,
            style = MaterialTheme.typography.labelMedium,
            fontWeight = FontWeight.Medium,
            color = colors.textMuted,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}
