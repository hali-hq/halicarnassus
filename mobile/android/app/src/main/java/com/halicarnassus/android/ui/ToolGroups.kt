package com.halicarnassus.android.ui

import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.PermissionState

/**
 * Back-to-back tool calls fold into one row as they arrive, matching the Mac's
 * `plugins/conversation/src/groups.rs`:
 * - A group is a run of at least [MIN_TOOL_GROUP_CALLS] tool calls and their
 *   adjacent thoughts (or empty assistant blocks). A message, question card,
 *   preview card, notice, or turn boundary ends the group.
 * - Groups start folded even while calls run or after one fails. A pending
 *   approval starts its group open so its controls are visible.
 * - Tapping the header overrides the default for the life of the group, keyed
 *   by the group's first item id so an expanded group stays open as it grows.
 */
const val MIN_TOOL_GROUP_CALLS = 2

/** A group's highest-priority call determines its aggregate status. */
enum class ToolCallStatus {
    Ok,
    Running,
    Failed,
    Pending,
}

/** What a transcript item is, as far as grouping goes. */
sealed interface GroupItemKind {
    data class Call(val status: ToolCallStatus) : GroupItemKind

    /** Thinking, or empty assistant text: part of a group it falls in. */
    data object Quiet : GroupItemKind

    /** Anything else (text, a user message, a question card, turn end): ends a group. */
    data object Other : GroupItemKind
}

/** A run of calls and quiet items, including thoughts at either end. */
data class ToolGroup(
    val items: IntRange,
    /** The call shown in the folded header, even while a later thought streams. */
    val lastCall: Int,
    val count: Int,
    val status: ToolCallStatus,
)

/** One row of the transcript list, in chronological order. */
sealed interface TranscriptRow {
    /** The item at [index], drawn as itself. */
    data class Item(val index: Int) : TranscriptRow

    /**
     * A group's header, folded (its items aren't rows) or unfolded. [images]:
     * a folded group's pictures ([groupImages]), shown under it.
     */
    data class Header(
        val group: ToolGroup,
        val folded: Boolean,
        val images: List<String> = emptyList(),
    ) : TranscriptRow
}

/** Classifies a transcript item for [findToolGroups]. */
fun itemGroupKind(item: ItemView): GroupItemKind = when (val body = item.body) {
    is ItemBody.Tool -> {
        val tool = body.tool
        // A question card, or a preview card of pictures: shown on its own, as a message is.
        if (tool.questions.isNotEmpty() || tool.preview != null) {
            GroupItemKind.Other
        } else {
            val status = when {
                tool.permission is PermissionState.Pending -> ToolCallStatus.Pending
                tool.permission == PermissionState.Denied -> ToolCallStatus.Failed
                tool.output?.error == true -> ToolCallStatus.Failed
                tool.output != null -> ToolCallStatus.Ok
                else -> ToolCallStatus.Running
            }
            GroupItemKind.Call(status)
        }
    }
    is ItemBody.Thinking -> GroupItemKind.Quiet
    // A reply that's only a picture (`![](/tmp/a.png)`) still shows.
    is ItemBody.Assistant ->
        if (body.blocks.isEmpty() && body.images.isEmpty()) GroupItemKind.Quiet else GroupItemKind.Other
    else -> GroupItemKind.Other
}

/** Finds all contiguous tool-call groups in [kinds], in order. */
fun findToolGroups(kinds: List<GroupItemKind>): List<ToolGroup> {
    val groups = mutableListOf<ToolGroup>()
    var at = 0
    while (at < kinds.size) {
        if (kinds[at] == GroupItemKind.Other) {
            at++
            continue
        }
        var end = at
        var lastCall = at
        var count = 0
        var status = ToolCallStatus.Ok
        while (end < kinds.size && kinds[end] != GroupItemKind.Other) {
            val kind = kinds[end]
            if (kind is GroupItemKind.Call) {
                count++
                if (kind.status > status) status = kind.status
                lastCall = end
            }
            end++
        }
        if (count >= MIN_TOOL_GROUP_CALLS) {
            groups += ToolGroup(
                items = at until end,
                lastCall = lastCall,
                count = count,
                status = status,
            )
        }
        at = end
    }
    return groups
}

/**
 * Builds the transcript's display rows for [len] items with [groups].
 * [isFolded] decides whether a group starting at `firstIndex` is folded, given
 * its default (`status != ToolCallStatus.Pending`).
 */
fun buildTranscriptRows(
    len: Int,
    groups: List<ToolGroup>,
    isFolded: (firstIndex: Int, defaultFolded: Boolean) -> Boolean,
): List<TranscriptRow> {
    val rows = ArrayList<TranscriptRow>(len)
    var groupIdx = 0
    var at = 0
    while (at < len) {
        val group = groups.getOrNull(groupIdx)
        if (group != null && group.items.first == at) {
            val folded = isFolded(at, group.status != ToolCallStatus.Pending)
            rows += TranscriptRow.Header(group, folded)
            groupIdx++
            if (folded) {
                at = group.items.last + 1
                continue
            }
        }
        rows += TranscriptRow.Item(at)
        at++
    }
    return rows
}

/** Convenience entry point mapping [items] directly into display rows. */
fun transcriptRows(
    items: List<ItemView>,
    foldedOverrides: Map<Long, Boolean>,
): List<TranscriptRow> {
    if (items.isEmpty()) return emptyList()
    val groups = findToolGroups(items.map(::itemGroupKind))
    val rows = buildTranscriptRows(items.size, groups) { firstIndex, defaultFolded ->
        foldedOverrides[items[firstIndex].id] ?: defaultFolded
    }
    return rows.map { row ->
        if (row is TranscriptRow.Header && row.folded) row.copy(images = groupImages(items, row.group.items)) else row
    }
}
