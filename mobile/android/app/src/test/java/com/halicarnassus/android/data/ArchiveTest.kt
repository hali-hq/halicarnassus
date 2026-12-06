package com.halicarnassus.android.data

import com.halicarnassus.android.ui.OpenForeground
import com.halicarnassus.android.ui.TranscriptActions
import com.halicarnassus.android.ui.decodeForeground
import com.halicarnassus.android.ui.encodeForeground
import com.halicarnassus.core.AnswerInfo
import com.halicarnassus.core.ArchiveOutcome
import com.halicarnassus.core.ArchivedPage
import com.halicarnassus.core.ArchivedTranscript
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

    private fun thread(id: String, gen: ULong = 1u) = ThreadInfo(
        id = id, title = id, project = "/p", cwd = "/p", branch = null, running = false,
        needsInput = false, pendingQuestion = false, bgAgents = 0, bgCommands = 0,
        unseen = false, background = false, updatedAt = 1, parent = null, model = null,
        modelId = null, modelName = null, effort = null, effortLevels = emptyList(),
        mode = null, context = null, outbox = emptyList(), archivedAt = 5, archiveGen = gen,
    )

    private fun item(id: Long) = ItemView(id = id, ix = id, at = null, body = ItemBody.Unknown)

    /** Records each call; list pages wait on [pages] until a test answers them. */
    private class FakeArchive : ArchiveApi {
        data class ListCall(val project: String?, val query: String?, val limit: UInt, val offset: UInt)

        val listCalls = mutableListOf<ListCall>()
        val pages = mutableListOf<CompletableDeferred<ArchivedPage>>()
        val calls = mutableListOf<String>()
        var archive: (String, Boolean) -> ArchiveOutcome = { _, _ -> ArchiveOutcome(true, 3u) }
        var fail: ClientException? = null
        var transcript = ArchivedTranscript("t", 0, emptyList())

        override suspend fun archivedThreads(project: String?, query: String?, limit: UInt, offset: UInt): ArchivedPage {
            listCalls += ListCall(project, query, limit, offset)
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
        api.pages[1].complete(ArchivedPage(listOf(thread("x")), hasMore = false))
        // The first answer arrives last: dropped.
        api.pages[0].complete(ArchivedPage(listOf(thread("stale")), hasMore = true))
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
        api.pages[0].complete(ArchivedPage((1..50).map { thread("t$it") }, hasMore = true))
        settle()
        list.loadMore()
        settle()
        assertEquals(FakeArchive.ListCall("/p", null, 50u, 50u), api.listCalls[1])
        api.pages[1].complete(ArchivedPage(listOf(thread("t50"), thread("t51")), hasMore = false))
        settle()
        assertEquals(51, list.threads.size)
        assertFalse(list.hasMore)

        // The archive changed: the same query reads as many as show, without emptying first.
        list.refresh()
        settle()
        assertEquals(51, list.threads.size)
        assertEquals(FakeArchive.ListCall("/p", null, 51u, 0u), api.listCalls[2])
        api.pages[2].complete(ArchivedPage(listOf(thread("t1")), hasMore = false))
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
        api.pages[1].complete(ArchivedPage(emptyList(), hasMore = false))
        settle()
        assertTrue(list.loaded)
    }

    @Test
    fun aFailedPageClearsOnRetryAndRetriesThatPage() = runBlocking {
        val api = FakeArchive()
        val list = ArchivedList(api, "/p", this)
        list.load("")
        settle()
        api.pages[0].complete(ArchivedPage((1..50).map { thread("t$it") }, hasMore = true))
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
        api.pages[2].complete(ArchivedPage(listOf(thread("t51")), hasMore = false))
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
        api.pages[0].complete(ArchivedPage(listOf(thread("a")), hasMore = true))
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
        api.pages[2].complete(ArchivedPage(listOf(thread("b")), hasMore = false))
        settle()
        assertEquals(listOf("b"), list.threads.map { it.id })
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
        val open = OpenForeground.Archived("mac", "t1", 18446744073709551615u, "Fix \u001F it", 42)
        val back = decodeForeground(encodeForeground(open)) as OpenForeground.Archived
        // The separator can't be in a saved title: it reads as a space.
        assertEquals(open.copy(title = "Fix   it"), back)
        val bare = OpenForeground.Archived("mac", "t1", 3u, null, null)
        assertEquals(bare, decodeForeground(encodeForeground(bare)))
        val empty = OpenForeground.Archived("mac", "t1", 3u, "", 1)
        assertEquals(empty, decodeForeground(encodeForeground(empty)))
    }
}
