package com.halicarnassus.android.ui

import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import com.halicarnassus.core.PictureView
import com.halicarnassus.core.PreviewCardView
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
                imageCaptions = images.map { "" },
                halCall = null,
                preview = null,
            ),
        ),
    )

    /** A `hal call preview show --title Tabs` of [pictures] (ref to caption, "" for none). */
    private fun shown(id: Long, vararg pictures: Pair<String, String>) = item(
        id,
        ItemBody.Tool(
            ToolView(
                name = "mcp__hal__hal",
                summary = "hal call preview show",
                input = "{}",
                output = ToolOutputView(text = "Showing", error = false, truncated = false),
                permission = null,
                questions = emptyList(),
                answers = emptyList(),
                images = pictures.map { it.first },
                imageCaptions = pictures.map { it.second },
                halCall = null,
                preview = PreviewCardView(
                    title = "Tabs",
                    about = "Tabs",
                    start = 0u,
                    pictures = pictures.map { PictureView(it.first, it.second.ifEmpty { null }) },
                ),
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
        assertEquals(listOf("a:1.png", "f:shot1", "f:shot2", "f:other"), threadImages(items).map { it.ref })
    }

    @Test
    fun aShownPictureKeepsItsCaptionAndTitleWhereverItOpens() {
        val transcript = items + shown(5, "f:shot1" to "Dark: check contrast", "f:new" to "")
        val pictures = threadImages(transcript)
        // Read first without one, shown later with one: the caption wins.
        assertEquals(GalleryPicture("f:shot1", "Dark: check contrast", "Tabs"), pictures[1])
        assertEquals(GalleryPicture("f:new", null, "Tabs"), pictures.last())
        assertEquals(GalleryPicture("a:1.png"), pictures[0])
    }

    @Test
    fun aPreviewCardOpensJustItsSetAtThePictureTapped() {
        val card = shown(5, "f:a" to "One", "f:b" to "Two")
        val gallery = GalleryState { threadImages(items + card) }
        val preview = ((card.body as ItemBody.Tool).tool.preview)!!
        gallery.open(preview.galleryPictures(), 1)
        assertEquals(listOf("f:a", "f:b"), gallery.shown.map { it.ref })
        assertEquals(1, gallery.page)
        assertEquals("Two", gallery.shown[gallery.page].caption)
        assertEquals("Tabs", gallery.shown[gallery.page].title)
    }

    @Test
    fun aPreviewCardEndsAToolGroup() {
        assertEquals(GroupItemKind.Other, itemGroupKind(shown(5, "f:a" to "")))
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
        assertEquals(listOf("a:1.png", "f:shot1", "f:shot2", "f:other", "f:new"), gallery.shown.map { it.ref })
        assertEquals(4, gallery.page)
        // A picture the transcript doesn't list (scrolled out, say): alone.
        gallery.open("f:elsewhere")
        assertEquals(listOf(GalleryPicture("f:elsewhere")), gallery.shown)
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
