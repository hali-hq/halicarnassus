package com.halicarnassus.android.ui

import android.content.Context
import androidx.core.content.edit
import java.net.URLDecoder
import java.net.URLEncoder
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** A new thread typed but not started yet, with the choices made for it. */
data class NewThreadDraft(
    val id: String,
    val hostId: String,
    val project: String,
    val text: String,
    val model: String? = null,
    val effort: String? = null,
    val mode: String? = null,
    val newWorktree: Boolean? = null,
    /** Orchestrate as the user chose it; `null`: as the project's setting says. */
    val orchestrate: Boolean? = null,
    /** The project's own Orchestrate setting when last known: for a start before its computer says it again. */
    val orchestrateDefault: Boolean? = null,
    /** Unix milliseconds. */
    val updatedAt: Long,
)

/** Every unsent draft: threads' composers by Mac and thread, and new threads by id. */
data class DraftsSnapshot(
    val threads: Map<ThreadDraftKey, String> = emptyMap(),
    val newThreads: Map<String, NewThreadDraft> = emptyMap(),
) {
    fun threadDraft(hostId: String, threadId: String): String? = threads[ThreadDraftKey(hostId, threadId)]

    /** A Mac's thread drafts, by thread id. */
    fun threadDrafts(hostId: String): Map<String, String> =
        threads.entries.filter { it.key.hostId == hostId }.associate { it.key.threadId to it.value }

    /** [project]'s new-thread drafts on [hostId], newest first. */
    fun newThreadDrafts(hostId: String, project: String): List<NewThreadDraft> =
        newThreads.values.filter { it.hostId == hostId && it.project == project }.sortedByDescending { it.updatedAt }
}

data class ThreadDraftKey(val hostId: String, val threadId: String)

/**
 * What the user typed and hasn't sent, across tab switches, thread switches,
 * rotation and restarts: a thread's composer text, and whole new threads (the
 * prompt and its model, effort, mode, worktree and Orchestrate choice).
 *
 * `load` and `save` are the storage (SharedPreferences in the app, a map in
 * tests); `save` with `null` removes the key. A new-thread draft deleted (by
 * Start or Discard) stays deleted for this process: a screen closing after it
 * flushes the text it still holds, and that mustn't bring it back. Likewise an
 * unpaired Mac's drafts aren't saved again until it's paired again.
 */
class DraftStore(
    load: () -> Map<String, String>,
    private val save: (key: String, value: String?) -> Unit,
    private val saveBatch: (Map<String, String?>) -> Unit = { batch ->
        batch.forEach { (k, v) -> save(k, v) }
    },
) {
    private val _drafts = MutableStateFlow(parse(load()))
    val drafts: StateFlow<DraftsSnapshot> = _drafts.asStateFlow()
    private val deleted = HashSet<String>()

    /** What [deleteNewThreadDraft] took, by id, for a start that fails to bring back. */
    private val taken = HashMap<String, NewThreadDraft>()

    /** Macs unpaired: nothing is saved for them (a closing screen's flush). */
    private val forgotten = HashSet<String>()

    fun threadDraft(hostId: String, threadId: String): String? = _drafts.value.threadDraft(hostId, threadId)

    /** Save [text] as the thread's draft; blank text removes it. */
    fun setThreadDraft(hostId: String, threadId: String, text: String) {
        val key = ThreadDraftKey(hostId, threadId)
        val cur = _drafts.value
        val value = text.takeIf { it.isNotBlank() && hostId !in forgotten }
        if (cur.threads[key] == value) return
        _drafts.value = cur.copy(threads = if (value == null) cur.threads - key else cur.threads + (key to value))
        save(threadKey(key), value)
    }

    fun restoreThreadDraft(hostId: String, threadId: String, returned: String) {
        val current = threadDraft(hostId, threadId).orEmpty()
        setThreadDraft(hostId, threadId, mergeReturned(current, returned))
    }

    fun clearThreadDraft(hostId: String, threadId: String) = setThreadDraft(hostId, threadId, "")

    fun newThreadDraft(id: String): NewThreadDraft? = _drafts.value.newThreads[id]

    /**
     * Save a new-thread draft; one with blank text is removed instead. Ignored
     * once [deleteNewThreadDraft] took it, unless [revive] (a start that failed).
     */
    fun setNewThreadDraft(draft: NewThreadDraft, revive: Boolean = false) {
        if (draft.hostId in forgotten) return
        if (revive) deleted.remove(draft.id) else if (draft.id in deleted) return
        if (draft.text.isBlank()) return removeNewThread(draft.id)
        val cur = _drafts.value
        if (cur.newThreads[draft.id] == draft) return
        _drafts.value = cur.copy(newThreads = cur.newThreads + (draft.id to draft))
        save(newKey(draft.id), encodeNewThreadDraft(draft))
    }

    /** Started or discarded: gone, and not saved again by a closing screen. Returns what it was. */
    fun deleteNewThreadDraft(id: String): NewThreadDraft? {
        deleted += id
        val removed = _drafts.value.newThreads[id]
        removed?.let { taken[id] = it }
        removeNewThread(id)
        return removed
    }

    /**
     * A start that failed gave its prompt back: draft [id] is listed again with
     * [text] and the choices it had, unless it already is (its screen saved it).
     * `false` when it isn't known (never saved, or from before a restart).
     */
    fun reviveNewThreadDraft(id: String, text: String): Boolean {
        if (id in _drafts.value.newThreads) return true
        val was = taken[id] ?: return false
        setNewThreadDraft(was.copy(text = text, updatedAt = System.currentTimeMillis()), revive = true)
        return true
    }

    /** An unpaired Mac: its drafts go, and nothing is saved for it until it's paired again. */
    fun forgetHost(hostId: String) {
        removeHosts { it == hostId }
        forgotten += hostId
    }

    /** Forget the drafts of Macs that are no longer paired; those that are may save again. */
    fun retainHosts(hostIds: Set<String>) {
        forgotten -= hostIds
        removeHosts { it !in hostIds }
    }

    private fun removeHosts(gone: (String) -> Boolean) {
        val cur = _drafts.value
        val removedThreads = cur.threads.keys.filter { gone(it.hostId) }
        val removedNew = cur.newThreads.values.filter { gone(it.hostId) }
        taken.values.removeAll { gone(it.hostId) }
        if (removedThreads.isEmpty() && removedNew.isEmpty()) return
        _drafts.value = cur.copy(
            threads = if (removedThreads.isEmpty()) cur.threads else cur.threads - removedThreads.toSet(),
            newThreads = if (removedNew.isEmpty()) cur.newThreads else cur.newThreads - removedNew.mapTo(HashSet()) { it.id },
        )
        val batch = HashMap<String, String?>(removedThreads.size + removedNew.size)
        for (key in removedThreads) batch[threadKey(key)] = null
        for (draft in removedNew) batch[newKey(draft.id)] = null
        saveBatch(batch)
    }

    private fun removeNewThread(id: String) {
        val cur = _drafts.value
        if (id !in cur.newThreads) return
        _drafts.value = cur.copy(newThreads = cur.newThreads - id)
        save(newKey(id), null)
    }

    companion object {
        private const val PREFS = "hal_drafts"
        private const val THREAD = "t:"
        private const val NEW = "n:"

        private fun threadKey(key: ThreadDraftKey) = "$THREAD${enc(key.hostId)}:${enc(key.threadId)}"
        private fun newKey(id: String) = "$NEW${enc(id)}"

        /** Saved values back into drafts; a key that doesn't read is skipped. */
        internal fun parse(values: Map<String, String>): DraftsSnapshot {
            val threads = HashMap<ThreadDraftKey, String>()
            val newThreads = HashMap<String, NewThreadDraft>()
            for ((key, value) in values) {
                when {
                    key.startsWith(THREAD) -> {
                        val parts = key.removePrefix(THREAD).split(':')
                        if (parts.size != 2 || value.isBlank()) continue
                        val host = dec(parts[0]) ?: continue
                        val thread = dec(parts[1]) ?: continue
                        threads[ThreadDraftKey(host, thread)] = value
                    }
                    key.startsWith(NEW) -> decodeNewThreadDraft(value)?.let { newThreads[it.id] = it }
                }
            }
            return DraftsSnapshot(threads, newThreads)
        }

        fun from(context: Context): DraftStore {
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            return DraftStore(
                load = { prefs.all.mapNotNull { (k, v) -> (v as? String)?.let { k to it } }.toMap() },
                save = { key, value ->
                    prefs.edit { if (value == null) remove(key) else putString(key, value) }
                },
                saveBatch = { batch ->
                    prefs.edit {
                        for ((key, value) in batch) {
                            if (value == null) remove(key) else putString(key, value)
                        }
                    }
                },
            )
        }
    }
}

private fun enc(s: String): String = URLEncoder.encode(s, "UTF-8")

private fun dec(s: String): String? = try {
    URLDecoder.decode(s, "UTF-8")
} catch (_: IllegalArgumentException) {
    null
}

/** A new-thread draft as `field=value&…`, each value URL-encoded; absent fields are left out. */
internal fun encodeNewThreadDraft(d: NewThreadDraft): String = buildList {
    add("v" to "1")
    add("id" to d.id)
    add("host" to d.hostId)
    add("project" to d.project)
    add("text" to d.text)
    d.model?.let { add("model" to it) }
    d.effort?.let { add("effort" to it) }
    d.mode?.let { add("mode" to it) }
    d.newWorktree?.let { add("worktree" to it.toString()) }
    d.orchestrate?.let { add("orchestrate" to it.toString()) }
    d.orchestrateDefault?.let { add("orchestrate-default" to it.toString()) }
    add("at" to d.updatedAt.toString())
}.joinToString("&") { (k, v) -> "$k=${enc(v)}" }

/** [encodeNewThreadDraft] read back, or `null` when it's damaged or missing what's needed. */
internal fun decodeNewThreadDraft(s: String): NewThreadDraft? {
    val fields = HashMap<String, String>()
    for (part in s.split('&')) {
        val eq = part.indexOf('=')
        if (eq <= 0) return null
        fields[part.substring(0, eq)] = dec(part.substring(eq + 1)) ?: return null
    }
    val id = fields["id"]?.takeIf { it.isNotEmpty() } ?: return null
    val host = fields["host"]?.takeIf { it.isNotEmpty() } ?: return null
    val project = fields["project"] ?: return null
    val text = fields["text"] ?: return null
    return NewThreadDraft(
        id = id,
        hostId = host,
        project = project,
        text = text,
        model = fields["model"],
        effort = fields["effort"],
        mode = fields["mode"],
        newWorktree = fields["worktree"]?.toBooleanStrictOrNull(),
        orchestrate = fields["orchestrate"]?.toBooleanStrictOrNull(),
        orchestrateDefault = fields["orchestrate-default"]?.toBooleanStrictOrNull(),
        updatedAt = fields["at"]?.toLongOrNull() ?: 0L,
    )
}
