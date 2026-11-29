package com.halicarnassus.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class AppActionTest {

    @Test
    fun parseAppActionOnlyInterceptsAppPrefix() {
        assertNull(parseAppAction("expand"))
        assertNull(parseAppAction("expand:0123456789abcdef"))
        assertNull(parseAppAction("copy:0123456789abcdef"))
        assertNull(parseAppAction("link:thread:abc"))
    }

    @Test
    fun parseAppActionRecognizesExpandVectorAndSwallowsUnknownAppActions() {
        assertEquals(
            AppAction.ExpandVector("d-0123456789abcdef"),
            parseAppAction("app:expand-vector:d-0123456789abcdef"),
        )
        assertEquals(AppAction.Unhandled, parseAppAction("app:expand-vector:"))
        assertEquals(AppAction.Unhandled, parseAppAction("app:future-action:foo"))
    }

    @Test
    fun sceneNameFromKeyStripsPluginAndVersion() {
        assertEquals("d-0123456789abcdef", sceneNameFromKey("hal.diagrams/d-0123456789abcdef@1"))
        assertEquals("chart", sceneNameFromKey("fake/chart@42"))
        assertEquals("a/b", sceneNameFromKey("my.plugin/a/b@3"))
        assertNull(sceneNameFromKey("no-slash@1"))
        assertNull(sceneNameFromKey("hal.diagrams/no-version"))
        assertNull(sceneNameFromKey("hal.diagrams/@1"))
    }
}
