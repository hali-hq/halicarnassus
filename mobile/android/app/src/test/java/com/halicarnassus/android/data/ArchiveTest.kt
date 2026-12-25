package com.halicarnassus.android.data

import com.halicarnassus.android.ui.OpenForeground
import com.halicarnassus.android.ui.TranscriptActions
import com.halicarnassus.android.ui.decodeForeground
import com.halicarnassus.android.ui.encodeForeground
import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.ArchiveOutcome
import com.halicarnassus.core.ArchivedPage
import com.halicarnassus.core.ArchivedTranscript
import com.halicarnassus.core.ArchivedUnder
import com.halicarnassus.core.ClientException
import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.ThreadInfo
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.yield
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ArchiveTest {
    private val busy = "The thread is busy."

    private fun thread(id: String, gen: ULong = 1u, parent: String? = null) = ThreadInfo(
        id = id, title = id, project = "/p", cwd = "/p", branch = null, running = false,
        needsInput = false, pendingQuestion = false, bgAgents = 0, bgCommands = 0,
        unseen = false, background = false, updatedAt = 1, parent = parent, model = null,
        modelId = null, modelName = null, effort = null, effortLevels = emptyList(),
        mode = null, context = null, outbox = emptyList(), archivedAt = 5, archiveGen = gen,
    )

    /** As the core makes one: `conversations` counts those whose parent isn't on the page, an older Mac's threads. */
    private fun page(threads: List<ThreadInfo>, hasMore: Boolean, total: UInt? = null, under: List<ArchivedUnder> = emptyList()): ArchivedPage {
        val ids = threads.map { it.id }.toSet()
        val count = if (total == null) threads.size else threads.count { it.parent !in ids }
        return ArchivedPage(threads, hasMore, conversations = count.toUInt(), total = total, under = under)
    }

    private fun item(id: Long) = ItemView(id = id, ix = id, at = null, body = ItemBody.Unknown)

    /** Records each call; list pages wait on [pages] until a test answers them. */
    private class FakeArchive : ArchiveApi {
        data class ListCall(val project: String?, val query: String?, val limit: UInt, val offset: UInt, val under: String? = null)

        val listCalls = mutableListOf<ListCall>()
        val pages = mutableListOf<CompletableDeferred<ArchivedPage>>()
        val calls = mutableListOf<String>()
        var archive: (String, Boolean) -> ArchiveOutcome = { _, _ -> ArchiveOutcome(true, 3u) }
        var fail: ClientException? = null
        var transcript = ArchivedTranscript("t", 0, emptyList())

        override suspend fun archivedThreads(project: String, query: String?, limit: UInt, offset: UInt, under: String?): ArchivedPage {
            listCalls += ListCall(project, query, limit, offset, under)
            val page = CompletableDeferred<ArchivedPage>()
            pages += page
            return page.await()
        }

        override suspend fun openArchived(thread: String, archiveGen: ULong, last: UInt): ArchivedTranscript {
            calls += "open $thread $archiveGen $last"
            fail?.let { throw it }
            return transcript
        }

        override suspend fun earlierArchived(thread: String, archiveGen: ULong, before: Long, count: UInt): ArchivedTranscript {
            calls += "earlier $thread $archiveGen $before $count"
            return transcript
        }

        override suspend fun archiveThread(thread: String, force: Boolean): ArchiveOutcome {
            calls += "archive $thread $force"
            return archive(thread, force)
        }

        override suspend fun unarchiveThread(thread: String, archiveGen: ULong) {
            calls += "unarchive $thread $archiveGen"
            fail?.let { throw it }
        }

        override suspend fun deleteArchivedThread(thread: String, archiveGen: ULong) {
            calls += "delete $thread $archiveGen"
            fail?.let { throw it }
        }
    }

    /** Let launched coroutines run up to their next suspension. */
    private suspend fun settle() = repeat(5) { yield() }

    @Test
    fun aBusyThreadAsksFirstAndForceArchivesIt() = runBlocking {
        val api = FakeArchive()
        api.archive = { _, force -> if (force) ArchiveOutcome(true, 9u) else throw ClientException.Host(busy) }
        assertEquals(ArchiveAttempt.Busy, archiveOrAsk(api, "t", force = false, busyReason = busy))
        assertEquals(ArchiveAttempt.Archived(9u), archiveOrAsk(api, "t", force = true, busyReason = busy))
        assertEquals(listOf("archive t false", "archive t true"), api.calls)
    }

    @Test
    fun anotherRefusalIsAFailureNotAQuestion() = runBlocking {
        val api = FakeArchive()
        api.archive = { _, _ -> throw ClientException.Host("No such thread") }
        assertEquals(ArchiveAttempt.Failed("No such thread"), archiveOrAsk(api, "t", force = false, busyReason = busy))
        // Forced, even the busy reason is just a failure: never ask twice.
        api.archive = { _, _ -> throw ClientException.Host(busy) }
        assertEquals(ArchiveAttempt.Failed(busy), archiveOrAsk(api, "t", force = true, busyReason = busy))
    }

    @Test
    fun anEmptyThreadDroppedOffersNoUndo() = runBlocking {
        val api = FakeArchive()
        api.archive = { _, _ -> ArchiveOutcome(false, null) }
        assertEquals(ArchiveAttempt.Discarded, archiveOrAsk(api, "t", force = false, busyReason = busy))
        // Archived without a generation can't be undone either.
        api.archive = { _, _ -> ArchiveOutcome(true, null) }
        assertEquals(ArchiveAttempt.Discarded, archiveOrAsk(api, "t", force = false, busyReason = busy))
    }

    @Test
    fun theControllerAsksAboutABusyThreadThenForces() = runBlocking {
        val api = FakeArchive()
        api.archive = { _, force -> if (force) ArchiveOutcome(true, 4u) else throw ClientException.Host(busy) }
        val done = mutableListOf<Pair<String, ArchiveAttempt>>()
        val controller = com.halicarnassus.android.ui.ArchiveController(api, this, busy = { busy }) { t, r -> done += t to r }
        controller.archive("t")
        settle()
        assertEquals("t", controller.askBusy)
        assertTrue(done.isEmpty())
        controller.confirmBusy()
        settle()
        assertNull(controller.askBusy)
        assertEquals(listOf("t" to ArchiveAttempt.Archived(4u)), done)
    }

    @Test
    fun aStaleSearchAnswerNeverReplacesTheLatest() = runBlocking {
        val api = FakeArchive()
        val list = ArchivedList(api, "/p", this)
        list.load("a")
        settle()
        list.load(" ab ")
        settle()
        assertEquals(listOf("a", "ab"), api.listCalls.map { it.query })
        assertEquals("ab", list.query)
        api.pages[1].complete(page(listOf(thread("x")), hasMore = false))
        // The first answer arrives last: dropped.
        api.pages[0].complete(page(listOf(thread("stale")), hasMore = true))
        settle()
        assertEquals(listOf("x"), list.threads.map { it.id })
        assertFalse(list.hasMore)
        assertFalse(list.loading)
    }

    @Test
    fun pagesFollowAndARefreshKeepsWhatShows() = runBlocking {
        val api = FakeArchive()
        val list = ArchivedList(api, "/p", this)
        list.load("")
        settle()
        assertEquals(FakeArchive.ListCall("/p", null, 50u, 0u), api.listCalls[0])
        api.pages[0].complete(page((1..50).map { thread("t$it") }, hasMore = true))
        settle()
        list.loadMore()
        settle()
        assertEquals(FakeArchive.ListCall("/p", null, 50u, 50u), api.listCalls[1])
        api.pages[1].complete(page(listOf(thread("t50"), thread("t51")), hasMore = false))
        settle()
        assertEquals(51, list.threads.size)
        assertFalse(list.hasMore)

        // The archive changed: the same query reads as far as before (t50 came twice), without emptying first.
        list.refresh()
        settle()
        assertEquals(51, list.threads.size)
        assertEquals(FakeArchive.ListCall("/p", null, 52u, 0u), api.listCalls[2])
        api.pages[2].complete(page(listOf(thread("t1")), hasMore = false))
        settle()
        assertEquals(listOf("t1"), list.threads.map { it.id })
    }

    @Test
    fun aFailedLoadSaysWhyUntilTheNext() = runBlocking {
        val api = FakeArchive()
        val list = ArchivedList(api, "/p", this)
        list.load("q")
        settle()
        api.pages[0].completeExceptionally(ClientException.NotConnected("offline"))
        settle()
        assertEquals("offline", list.error)
        assertFalse(list.loaded)
        list.refresh()
        settle()
        assertNull(list.error)
        assertEquals("q", api.listCalls[1].query)
        api.pages[1].complete(page(emptyList(), hasMore = false))
        settle()
        assertTrue(list.loaded)
    }

    @Test
    fun aFailedPageClearsOnRetryAndRetriesThatPage() = runBlocking {
        val api = FakeArchive()
        val list = ArchivedList(api, "/p", this)
        list.load("")
        settle()
        api.pages[0].complete(page((1..50).map { thread("t$it") }, hasMore = true))
        settle()
        list.loadMore()
        settle()
        api.pages[1].completeExceptionally(ClientException.Disconnected("lost"))
        settle()
        assertEquals("lost", list.error)
        // Retry asks for the page that failed, not the first, and the error goes at once.
        list.retry()
        settle()
        assertNull(list.error)
        assertEquals(FakeArchive.ListCall("/p", null, 50u, 50u), api.listCalls[2])
        api.pages[2].complete(page(listOf(thread("t51")), hasMore = false))
        settle()
        assertEquals(51, list.threads.size)
        assertNull(list.error)
    }

    @Test
    fun aFailedRefreshUnderShownRowsRetriesTheRefresh() = runBlocking {
        val api = FakeArchive()
        val list = ArchivedList(api, "/p", this)
        list.load("")
        settle()
        api.pages[0].complete(page(listOf(thread("a")), hasMore = true))
        settle()
        list.refresh()
        settle()
        api.pages[1].completeExceptionally(ClientException.Disconnected("lost"))
        settle()
        // What showed stays, with the error under it.
        assertEquals(listOf("a"), list.threads.map { it.id })
        assertEquals("lost", list.error)
        list.retry()
        settle()
        assertEquals(0u, api.listCalls[2].offset)
        api.pages[2].complete(page(listOf(thread("b")), hasMore = false))
        settle()
        assertEquals(listOf("b"), list.threads.map { it.id })
    }

    @Test
    fun pagesOfConversationsNestAndCountByTheirTops() = runBlocking {
        val api = FakeArchive()
        val list = ArchivedList(api, "/p", this, under = "live")
        list.load("")
        settle()
        assertEquals(FakeArchive.ListCall("/p", null, 50u, 0u, "live"), api.listCalls[0])
        // One larger than a page of single threads comes whole.
        val big = listOf(thread("top", parent = "live")) + (1..250).map { thread("w$it", parent = "top") }
        api.pages[0].complete(page(big, hasMore = true, total = 2u))
        settle()
        assertEquals(251, list.rows.size)
        assertEquals(listOf(0, 1, 1), list.rows.take(3).map { it.depth })
        list.loadMore()
        settle()
        assertEquals("one conversation shows, so the next is at 1", 1u, api.listCalls[1].offset)

        // The archive changes while that page loads: its answer is dropped, and
        // the page can be asked for again once the refresh is in.
        list.refresh()
        settle()
        assertEquals(FakeArchive.ListCall("/p", null, 50u, 0u, "live"), api.listCalls[2])
        api.pages[1].complete(page(listOf(thread("stale")), hasMore = false, total = 2u))
        settle()
        list.loadMore()
        settle()
        assertEquals("not while the refresh runs", 3, api.listCalls.size)
        api.pages[2].complete(page(listOf(thread("top", parent = "live")), hasMore = true, total = 2u))
        settle()
        assertEquals(listOf("top"), list.threads.map { it.id })
        list.loadMore()
        settle()
        assertEquals(1u, api.listCalls[3].offset)
        api.pages[3].complete(page(listOf(thread("next", parent = "live")), hasMore = false, total = 2u))
        settle()
        assertEquals(listOf("top", "next"), list.rows.map { it.thread.id })
    }

    @Test
    fun pagesThatEndEarlyStillReachEveryConversation() = runBlocking {
        // 300 threads: two alone, one with 249 under it, then 48 alone; the
        // Mac's rule, which ends a page at 200 threads or before a big one.
        val families = listOf(listOf(thread("t0")), listOf(thread("t1"))) +
            listOf(listOf(thread("big")) + (1..249).map { thread("w$it", parent = "big") }) +
            (0 until 48).map { listOf(thread("s$it")) }
        val api = object : ArchiveApi by FakeArchive() {
            val asked = mutableListOf<Pair<Int, Int>>()
            override suspend fun archivedThreads(project: String, query: String?, limit: UInt, offset: UInt, under: String?): ArchivedPage {
                asked += offset.toInt() to limit.toInt()
                val threads = mutableListOf<ThreadInfo>()
                var at = offset.toInt()
                for (family in families.drop(at).take(limit.toInt())) {
                    if (threads.isNotEmpty() && threads.size + family.size > 200) break
                    threads += family
                    at++
                }
                return page(threads, hasMore = at < families.size, total = families.size.toUInt())
            }
        }
        val list = ArchivedList(api, "/p", this)
        list.load("")
        settle()
        assertEquals(2, list.threads.size)
        while (list.hasMore) {
            list.loadMore()
            settle()
        }
        assertEquals(listOf(0, 2, 3), api.asked.map { it.first })
        assertEquals(300, list.threads.size)
        assertEquals(51, list.next)

        // A refresh reads on until it has all that showed.
        api.asked.clear()
        list.refresh()
        settle()
        assertEquals(listOf(0 to 51, 2 to 49, 3 to 48), api.asked)
        assertEquals(300, list.threads.size)
        assertFalse(list.hasMore)
    }

    @Test
    fun anOlderMacsPagesStayFlat() = runBlocking {
        val api = FakeArchive()
        val list = ArchivedList(api, "/p", this)
        list.load("")
        settle()
        api.pages[0].complete(page(listOf(thread("child", parent = "top"), thread("top")), hasMore = true))
        settle()
        assertEquals(listOf("child" to 0, "top" to 0), list.rows.map { it.thread.id to it.depth })
        list.loadMore()
        settle()
        assertEquals(2u, api.listCalls[1].offset)
        api.pages[1].complete(page(emptyList(), hasMore = false))
        settle()
    }

    @Test
    fun theCountsComeFirstAndAListOnlyOnceUnfolded() = runBlocking {
        val api = FakeArchive()
        val archive = ProjectArchive(api, "/p", this)
        archive.refresh()
        settle()
        assertEquals(listOf(FakeArchive.ListCall("/p", null, 0u, 0u)), api.listCalls)
        api.pages[0].complete(
            page(emptyList(), hasMore = true, total = 3u, under = listOf(ArchivedUnder("live", 1u, 4u))),
        )
        settle()
        assertEquals(3, archive.total)
        assertTrue(archive.any)
        assertEquals(4u, archive.under.getValue("live").threads)

        archive.toggle("live")
        settle()
        assertEquals("live", api.listCalls[1].under)
        api.pages[1].complete(page(listOf(thread("w", parent = "live")), hasMore = false, total = 1u))
        settle()
        // The archive changed: the counts and what's unfolded, nothing else.
        archive.refresh()
        settle()
        assertEquals(listOf(null, "live"), api.listCalls.drop(2).map { it.under })
        api.pages[2].complete(page(emptyList(), hasMore = false, total = 0u))
        api.pages[3].complete(page(emptyList(), hasMore = false, total = 0u))
        settle()
        assertFalse(archive.any)
        assertTrue(archive.under.isEmpty())
        // Folded again, it isn't read.
        archive.toggle("live")
        archive.refresh()
        settle()
        assertEquals(5, api.listCalls.size)
        api.pages[4].complete(page(emptyList(), hasMore = false, total = 0u))
        settle()
    }

    @Test
    fun anOlderMacOrAFailedCountShowsTheRowWithNoNumber() = runBlocking {
        val api = FakeArchive()
        val old = ProjectArchive(api, "/p", this)
        old.refresh()
        settle()
        api.pages[0].complete(page(emptyList(), hasMore = true))
        settle()
        assertNull(old.total)
        assertTrue(old.any)
        old.refresh()
        settle()
        api.pages[1].complete(page(emptyList(), hasMore = false))
        settle()
        assertFalse("nothing archived there", old.any)

        val failed = ProjectArchive(api, "/p", this)
        failed.refresh()
        settle()
        api.pages[2].completeExceptionally(ClientException.Disconnected("lost"))
        settle()
        assertTrue(failed.any)
        // One that was counted keeps its number through a failure.
        failed.refresh()
        settle()
        api.pages[3].complete(page(emptyList(), hasMore = true, total = 2u))
        settle()
        failed.refresh()
        settle()
        api.pages[4].completeExceptionally(ClientException.Disconnected("lost"))
        settle()
        assertEquals(2, failed.total)
    }

    @Test
    fun aRestoredThreadLeavesEveryListAtOnce() = runBlocking {
        val api = FakeArchive()
        val archive = ProjectArchive(api, "/p", this)
        archive.toggle(PROJECT_ARCHIVE)
        archive.found.load("x")
        settle()
        api.pages.forEach { it.complete(page(listOf(thread("a"), thread("b")), hasMore = false, total = 2u)) }
        settle()
        archive.remove("a")
        assertEquals(listOf("b"), archive.list(PROJECT_ARCHIVE).threads.map { it.id })
        assertEquals(listOf("b"), archive.found.threads.map { it.id })
    }

    /** What the archived screen does with a tap on Send: restores, then sends once it's live. */
    private suspend fun tapSend(api: ArchiveApi, live: Set<String>, sent: MutableList<String>): String? =
        restoreForMessage(api, "t", 7u) { "t" in live }.also { if (it == null) sent += "hello" }

    @Test
    fun aMessageRestoresThenGoesOut() = runBlocking {
        val api = FakeArchive()
        val sent = mutableListOf<String>()
        assertNull(tapSend(api, emptySet(), sent))
        assertEquals(listOf("unarchive t 7"), api.calls)
        assertEquals(listOf("hello"), sent)
    }

    @Test
    fun aRefusedRestoreSendsNothing() = runBlocking {
        val api = FakeArchive()
        val sent = mutableListOf<String>()
        api.fail = ClientException.Host("That archived thread was restored or deleted since.")
        assertEquals("That archived thread was restored or deleted since.", tapSend(api, emptySet(), sent))
        api.fail = ClientException.NotConnected("Not connected to the computer")
        assertEquals("Not connected to the computer", tapSend(api, emptySet(), sent))
        assertTrue(sent.isEmpty())
    }

    @Test
    fun aLostRestoreReplySendsOnceAfterReconnecting() = runBlocking {
        val api = FakeArchive()
        val live = mutableSetOf<String>()
        val sent = mutableListOf<String>()
        // The computer restored it, but the connection dropped before it said so.
        api.fail = ClientException.Disconnected("lost")
        assertEquals("lost", tapSend(api, live, sent))
        assertTrue("the text stays; nothing went out", sent.isEmpty())
        // Reconnected: it's in the live list, so it isn't restored again.
        live += "t"
        assertNull(tapSend(api, live, sent))
        assertEquals(listOf("unarchive t 7"), api.calls)
        assertEquals(listOf("hello"), sent)
    }

    @Test
    fun aThreadThatTurnedLiveDuringARefusedRestoreGetsTheMessage() = runBlocking {
        val live = mutableSetOf<String>()
        val sent = mutableListOf<String>()
        val api = object : ArchiveApi by FakeArchive() {
            override suspend fun unarchiveThread(thread: String, archiveGen: ULong) {
                live += thread // Restored on another device first.
                throw ClientException.Host("restored since")
            }
        }
        assertNull(tapSend(api, live, sent))
        assertEquals(listOf("hello"), sent)
    }

    @Test
    fun anUndoLeftWaitingGoesStale() {
        val notice = ArchivedNotice("t", 3u, atMs = 1_000)
        assertTrue(notice.fresh(1_000 + ARCHIVED_UNDO_FRESH_MS))
        assertFalse(notice.fresh(1_001 + ARCHIVED_UNDO_FRESH_MS))
        // A clock that went backwards (a reboot) is not fresh either.
        assertFalse(notice.fresh(999))
    }

    @Test
    fun thePreviewPassesItsGenerationEverywhere() = runBlocking {
        val api = FakeArchive()
        api.transcript = ArchivedTranscript("t", earlier = 10, items = listOf(item(10), item(11)))
        val preview = ArchivedPreview(api, "t", 7u, this)
        preview.open()
        settle()
        assertTrue(preview.loaded)
        assertEquals(listOf(10L, 11L), preview.items.map { it.id })
        api.transcript = ArchivedTranscript("t", earlier = 0, items = listOf(item(8), item(9)))
        preview.loadEarlier()
        settle()
        assertEquals(listOf(8L, 9L, 10L, 11L), preview.items.map { it.id })
        assertEquals(0L, preview.earlier)
        assertNull(preview.restore())
        assertNull(preview.delete())
        assertEquals(
            listOf("open t 7 50", "earlier t 7 10 50", "unarchive t 7", "delete t 7"),
            api.calls,
        )
    }

    @Test
    fun aPreviewOfAThreadGoneElsewhereSaysSo() = runBlocking {
        val api = FakeArchive()
        api.fail = ClientException.Host("That thread is no longer in the archive")
        val preview = ArchivedPreview(api, "t", 7u, this)
        preview.open()
        settle()
        assertFalse(preview.loaded)
        assertEquals("That thread is no longer in the archive", preview.error)
        assertEquals("That thread is no longer in the archive", preview.restore())
        assertEquals("That thread is no longer in the archive", preview.delete())
    }

    @Test
    fun transcriptsAreAnswerableUnlessReadOnly() {
        val live = object : TranscriptActions {
            override val failures = 0
            override fun answerPermission(item: Long, allow: Boolean, remember: Boolean) = Unit
            override fun answerQuestion(item: Long, answers: List<AnswerInfo>) = Unit
        }
        assertFalse(live.readOnly)
    }

    @Test
    fun anArchivedForegroundSurvivesSavingItsState() {
        val open = OpenForeground.Archived("mac", "t1", 18446744073709551615u, "Fix \u001F it", 42, "/p/site")
        val back = decodeForeground(encodeForeground(open)) as OpenForeground.Archived
        // The separator can't be in a saved title: it reads as a space.
        assertEquals(open.copy(title = "Fix   it"), back)
        val bare = OpenForeground.Archived("mac", "t1", 3u, null, null, "/p")
        assertEquals(bare, decodeForeground(encodeForeground(bare)))
        val empty = OpenForeground.Archived("mac", "t1", 3u, "", 1, "/p")
        assertEquals(empty, decodeForeground(encodeForeground(empty)))
    }
}
