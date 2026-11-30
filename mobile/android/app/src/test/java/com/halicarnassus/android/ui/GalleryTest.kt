package com.halicarnassus.android.ui

import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.ToolOutputView
import com.halicarnassus.core.ToolView
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class GalleryTest {
    private fun item(id: Long, body: ItemBody) = ItemView(id = id, ix = id, at = null, body = body)

    private fun read(id: Long, vararg images: String) = item(
        id,
        ItemBody.Tool(
            ToolView(
                name = "Read",
                summary = "shot.png",
                input = "{}",
                output = ToolOutputView(text = "[image]", error = false, truncated = false),
                permission = null,
                questions = emptyList(),
                answers = emptyList(),
                images = images.toList(),
                halCall = null,
            ),
        ),
    )

    private val items = listOf(
        item(0, ItemBody.User(text = "look", images = listOf("a:1.png"), sender = null, fromOther = false)),
        read(1, "f:shot1"),
        read(2, "f:shot2"),
        item(3, ItemBody.Thinking(text = "hm", streaming = false)),
        item(4, ItemBody.Assistant(blocks = emptyList(), streaming = false, images = listOf("f:shot2", "f:other"))),
    )

    @Test
    fun aThreadsPicturesAreInOrderOnceEach() {
        assertEquals(listOf("a:1.png", "f:shot1", "f:shot2", "f:other"), threadImages(items))
    }

    @Test
    fun aGroupsPicturesAreItsCallsOnly() {
        assertEquals(listOf("f:shot1", "f:shot2"), groupImages(items, 1..3))
        assertTrue(groupImages(items, 10..12).isEmpty())
    }

    @Test
    fun theViewerOpensAmongTheThreadsPicturesOrAlone() {
        val transcript = items.toMutableList()
        val gallery = GalleryState { threadImages(transcript) }
        gallery.open("f:shot2")
        assertTrue(gallery.open)
        assertEquals(2, gallery.page)
        assertEquals(4, gallery.shown.size)
        // Read when it opens: a picture that arrived since is among them.
        transcript += read(5, "f:new")
        gallery.open("f:new")
        assertEquals(listOf("a:1.png", "f:shot1", "f:shot2", "f:other", "f:new"), gallery.shown)
        assertEquals(4, gallery.page)
        // A picture the transcript doesn't list (scrolled out, say): alone.
        gallery.open("f:elsewhere")
        assertEquals(listOf("f:elsewhere"), gallery.shown)
        assertEquals(0, gallery.page)
        gallery.close()
        assertTrue(!gallery.open)
    }

    @Test
    fun aFoldedGroupsRowCarriesItsPictures() {
        val rows = transcriptRows(items, emptyMap())
        val header = rows.filterIsInstance<TranscriptRow.Header>().single()
        assertTrue(header.folded)
        assertEquals(listOf("f:shot1", "f:shot2"), header.images)
        // Unfolded, each call shows its own.
        val open = transcriptRows(items, mapOf(1L to false)).filterIsInstance<TranscriptRow.Header>().single()
        assertTrue(open.images.isEmpty())
    }

    @Test
    fun aReplyThatsOnlyAPictureIsntFoldedAway() {
        val picture = item(9, ItemBody.Assistant(blocks = emptyList(), streaming = false, images = listOf("f:a")))
        assertEquals(GroupItemKind.Other, itemGroupKind(picture))
        val empty = item(10, ItemBody.Assistant(blocks = emptyList(), streaming = true, images = emptyList()))
        assertEquals(GroupItemKind.Quiet, itemGroupKind(empty))
    }
}
