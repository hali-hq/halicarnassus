package com.halicarnassus.android

import android.graphics.Color
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.ui.HalAppUi
import com.halicarnassus.android.ui.HalTheme

/**
 * The one activity. It takes no links from outside: a pairing code comes
 * only from the in-app scanner or a paste, so no other app or web page can
 * push one in.
 */
class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val app = application as HalApp
        setContent {
            val choice by app.themes.choice.collectAsStateWithLifecycle()
            val fontScale by app.themes.fontScale.collectAsStateWithLifecycle()
            val appIcon by app.appIcons.icon.collectAsStateWithLifecycle()
            HalTheme(choice = choice, fontScale = fontScale) {
                val isLight = HalTheme.colors.isLight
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
            }
        }
    }
}
