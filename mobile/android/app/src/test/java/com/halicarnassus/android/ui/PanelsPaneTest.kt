package com.halicarnassus.android.ui

import com.halicarnassus.android.data.MountedViewState
import com.halicarnassus.core.PanelInfo
import com.halicarnassus.core.PanelScope
import com.halicarnassus.core.UiDirection
import com.halicarnassus.core.UiKind
import com.halicarnassus.core.UiNode
import com.halicarnassus.core.UiPosition
import com.halicarnassus.core.UiScroll
import com.halicarnassus.core.UiSides
import com.halicarnassus.core.UiStyle
import com.halicarnassus.core.UiText
import com.halicarnassus.core.UiTextAlign
import com.halicarnassus.core.UiTree
import com.halicarnassus.core.UiWeight
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PanelsPaneTest {
    private val tasks = PanelInfo(
        show = "panel:halicarnassus.tasks/tasks",
        title = "Tasks",
        plugin = "halicarnassus.tasks",
        project = "/repo/hali",
        scope = PanelScope.PROJECT,
        icon = "circle-check",
    )
    private val notes = PanelInfo(
        show = "panel:user.notes/main",
        title = "Notes",
        plugin = "user.notes",
        project = null,
        scope = PanelScope.PROJECT,
        icon = null,
    )

    @Test
    fun resolveSelectedPanelKeepsSelectionOrFallsBackToFirst() {
        assertNull(resolveSelectedPanel(emptyList(), tasks.show))
        assertEquals(tasks, resolveSelectedPanel(listOf(tasks, notes), null))
        assertEquals(notes, resolveSelectedPanel(listOf(tasks, notes), notes.show))
        // Previously selected panel disappeared from catalog: falls back cleanly to first.
        assertEquals(tasks, resolveSelectedPanel(listOf(tasks), notes.show))
    }

    @Test
    fun aLimitedPanelShowsBesideItsThreadsOnly() {
        fun thread(show: String, threads: List<String>? = null) = PanelInfo(
            show = show,
            title = show,
            plugin = "p",
            project = null,
            scope = PanelScope.THREAD,
            icon = null,
            threads = threads,
        )
        val changes = thread("panel:p/changes")
        val subthreads = thread(SUBTHREADS_PANEL)
        fun shown(run: List<String>?, id: String, family: Boolean = false) =
            threadPanelsOf(listOf(tasks, changes, thread("panel:p/run", run), subthreads), id, family).map { it.show }
        assertEquals(listOf("panel:p/changes", "panel:p/run"), shown(listOf("lead"), "lead"))
        assertEquals(listOf("panel:p/changes"), shown(listOf("lead"), "plain"))
        // A thread with workers that isn't a coordinator has its Subthreads, and no run.
        assertEquals(listOf("panel:p/changes", SUBTHREADS_PANEL), shown(listOf("lead"), "plain", family = true))
        assertEquals(listOf("panel:p/changes"), shown(emptyList(), "lead"))
        // An older host sets no limits: shown on every thread, as before.
        assertEquals(listOf("panel:p/changes", "panel:p/run"), shown(null, "plain"))
        // Another coordinator started: the same list here, so nothing draws again.
        fun panels(run: List<String>) = threadPanelsOf(listOf(changes, thread("panel:p/run", run)), "lead", false)
        assertEquals(panels(listOf("lead")), panels(listOf("lead", "other")))
        // The one selected went: the first of the rest.
        assertEquals(changes, resolveSelectedPanel(threadPanelsOf(listOf(changes), "plain", false), "panel:p/run"))
    }

    @Test
    fun goneStateDistinguishesWaitingFromFinal() {
        val finalGone = MountedViewState.Gone("Plugin stopped")
        val waitingGone = MountedViewState.Gone("Not offered yet", waiting = true)
        assertFalse(finalGone.waiting)
        assertTrue(waitingGone.waiting)
    }

    @Test
    fun resolveAppPanelTitleUsesLiveCatalogTitleThenFallbackThenShow() {
        val usage = PanelInfo(
            show = "panel:hal.usage/pane",
            title = "Token usage",
            plugin = "hal.usage",
            project = null,
            scope = PanelScope.APP,
            icon = "columns",
        )
        val schedules = PanelInfo(
            show = "panel:hal.schedules/pane",
            title = "Schedules",
            plugin = "hal.schedules",
            project = null,
            scope = PanelScope.APP,
            icon = "clock",
        )
        assertEquals(
            "Token usage",
            resolveAppPanelTitle(listOf(usage, schedules), usage.show, "Old title"),
        )
        assertEquals(
            "Saved title",
            resolveAppPanelTitle(listOf(schedules), usage.show, "Saved title"),
        )
        assertEquals(
            usage.show,
            resolveAppPanelTitle(emptyList(), usage.show, "   "),
        )
    }

    @Test
    fun mountContextAndKeyMatchPanelScope() {
        assertEquals(null to null, mountContextForScope(PanelScope.APP, "/repo", "t-1"))
        assertEquals("/repo" to null, mountContextForScope(PanelScope.PROJECT, "/repo", "t-1"))
        assertEquals("/repo" to "t-1", mountContextForScope(PanelScope.THREAD, "/repo", "t-1"))

        assertEquals("panel:a/b", panelMountKey("panel:a/b", PanelScope.APP, "t-1"))
        assertEquals("panel:a/b", panelMountKey("panel:a/b", PanelScope.PROJECT, "t-1"))
        assertEquals("panel:a/b@t-1", panelMountKey("panel:a/b", PanelScope.THREAD, "t-1"))
        assertEquals("panel:a/b@t-2", panelMountKey("panel:a/b", PanelScope.THREAD, "t-2"))
    }

    private fun emptyStyle(): UiStyle = UiStyle(
        direction = UiDirection.COLUMN,
        wrap = false,
        grow = 0f,
        shrink = 1f,
        gap = 0f,
        alignItems = null,
        justify = null,
        alignSelf = null,
        width = null,
        height = null,
        minWidth = null,
        minHeight = null,
        maxWidth = null,
        maxHeight = null,
        aspectRatio = null,
        padding = UiSides(0f, 0f, 0f, 0f),
        margin = UiSides(0f, 0f, 0f, 0f),
        position = UiPosition.RELATIVE,
        top = null,
        right = null,
        bottom = null,
        left = null,
        overflowHidden = false,
        scroll = UiScroll.NONE,
        background = null,
        border = UiSides(0f, 0f, 0f, 0f),
        borderColor = null,
        radius = 0f,
        shadow = false,
        opacity = 1f,
        objectCover = false,
        panZoom = false,
        text = UiText(
            color = 0xFFFFFFFFu,
            size = null,
            weight = UiWeight.NORMAL,
            mono = false,
            italic = false,
            lineHeight = null,
            truncate = false,
            align = UiTextAlign.START,
            nowrap = false,
            underline = false,
            strikethrough = false,
        ),
    )

    private fun node(
        key: String,
        kind: UiKind = UiKind.Container,
        children: List<UInt> = emptyList(),
        onTap: String? = null,
    ): UiNode = UiNode(
        kind = kind,
        key = key,
        style = emptyStyle(),
        children = children,
        onTap = onTap,
        onLongPress = null,
        tooltip = null,
    )

    private fun tree(vararg nodes: UiNode, root: UInt = 0u): UiTree = UiTree(
        view = 1uL,
        rev = 1uL,
        root = root,
        nodes = nodes.toList(),
    )

    @Test
    fun findPanelBackActionFindsKnownAndArrowLeftBackButtons() {
        assertNull(findPanelBackAction(tree()))
        assertNull(findPanelBackAction(tree(node("open", onTap = "open:T-1"))))
        assertEquals("back", findPanelBackAction(tree(node("b", onTap = "back"))))
        assertEquals("phone:back", findPanelBackAction(tree(node("b", onTap = "phone:back"))))
        assertEquals("source:overview", findPanelBackAction(tree(node("b", onTap = "source:overview"))))

        // Realistic top-down pre-order tree (root = 0, parent before children) with nested clickables:
        // picks the innermost clickable control wrapping arrow-left.
        val genericTree = tree(
            node("root", children = listOf(1u), onTap = "outer:ignored"),
            node("btn", children = listOf(2u), onTap = "custom:list"),
            node("ic", kind = UiKind.Icon("arrow-left")),
        )
        assertEquals("custom:list", findPanelBackAction(genericTree))

        // Local app: actions are never treated as plugin back actions.
        val appActionTree = tree(
            node("btn", children = listOf(1u), onTap = "app:expand-vector:x"),
            node("ic", kind = UiKind.Icon("arrow-left")),
        )
        assertNull(findPanelBackAction(appActionTree))

        // Malformed OOB, UInt.MAX_VALUE, and cyclic indices do not crash or loop.
        val cyclicTree = tree(
            node("root", children = listOf(0u, 99u, UInt.MAX_VALUE)),
        )
        assertNull(findPanelBackAction(cyclicTree))
    }

    @Test
    fun aLinksPanelMountsInTheProjectOnScreenWhenItServesIt() {
        val projects = listOf("/repo/other", "/repo/hali", "/repo/hali/sub")
        // Every project's: the one on screen, else the Mac's first.
        assertEquals("/repo/other", linkPanelProject(notes, "/repo/other", projects))
        assertEquals("/repo/other", linkPanelProject(notes, null, projects))
        // A scoped plugin's: only its repo, or a folder in it.
        assertEquals("/repo/hali/sub", linkPanelProject(tasks, "/repo/hali/sub", projects))
        assertEquals("/repo/hali", linkPanelProject(tasks, "/repo/other", projects))
        assertNull(linkPanelProject(tasks, "/repo/halibut", listOf("/repo/halibut")))
        // An app panel takes none.
        assertNull(linkPanelProject(notes.copy(scope = PanelScope.APP), "/repo/other", projects))
    }
}
