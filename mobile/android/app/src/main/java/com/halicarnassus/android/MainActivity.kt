package com.halicarnassus.android

import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.ui.DebugPluginPanelDialog
import com.halicarnassus.android.ui.HalAppUi
import com.halicarnassus.android.ui.HalTheme
import com.halicarnassus.android.ui.toPluginThemeTokens

/**
 * The one activity. It takes no links from outside: a pairing code comes
 * only from the in-app scanner or a paste, so no other app or web page can
 * push one in.
 */
class MainActivity : ComponentActivity() {
    /** Debug-only panel reference passed via `am start --es debug_panel …` for emulator tests. */
    private var debugPanel by mutableStateOf<String?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        readDebugPanel(intent)
        val app = application as HalApp
        setContent {
            val choice by app.themes.choice.collectAsStateWithLifecycle()
            val fontScale by app.themes.fontScale.collectAsStateWithLifecycle()
            val appIcon by app.appIcons.icon.collectAsStateWithLifecycle()
            HalTheme(choice = choice, fontScale = fontScale) {
                val halColors = HalTheme.colors
                val isLight = halColors.isLight
                LaunchedEffect(halColors) {
                    app.hub.setTheme(halColors.toPluginThemeTokens(), dark = !isLight)
                }
                SideEffect {
                    val statusBar = SystemBarStyle.auto(
                        lightScrim = Color.TRANSPARENT,
                        darkScrim = Color.TRANSPARENT,
                    ) { !isLight }
                    val navBar = SystemBarStyle.auto(
                        lightScrim = 0xE6F6F1E4.toInt(),
                        darkScrim = 0xCC0E0E10.toInt(),
                    ) { !isLight }
                    enableEdgeToEdge(statusBarStyle = statusBar, navigationBarStyle = navBar)
                }
                HalAppUi(
                    hub = app.hub,
                    themeChoice = choice,
                    onChooseTheme = app.themes::set,
                    fontScale = fontScale,
                    onChooseFontScale = app.themes::setFontScale,
                    appIcon = appIcon,
                    onChooseAppIcon = app.appIcons::set,
                )
                if (BuildConfig.DEBUG) {
                    val show = debugPanel
                    val machines by app.hub.machines.collectAsStateWithLifecycle()
                    val active by app.hub.active.collectAsStateWithLifecycle()
                    val target = active?.let { id -> machines.firstOrNull { it.hostId == id } } ?: machines.firstOrNull()
                    if (show != null && target != null) {
                        DebugPluginPanelDialog(
                            machine = target,
                            show = show,
                            onDismiss = { debugPanel = null },
                        )
                    }
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        (application as HalApp).hub.syncNotifications()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        readDebugPanel(intent)
    }

    private fun readDebugPanel(intent: Intent?) {
        if (BuildConfig.DEBUG) {
            intent?.getStringExtra("debug_panel")?.takeIf { it.isNotBlank() }?.let {
                debugPanel = it
            }
        }
    }
}
