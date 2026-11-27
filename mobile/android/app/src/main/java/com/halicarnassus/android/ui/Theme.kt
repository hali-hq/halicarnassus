package com.halicarnassus.android.ui

import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily

/** Before Android 12, a scheme seeded from the app icon's blue and stone. */
private val LightColors = lightColorScheme(
    primary = Color(0xFF35618E),
    onPrimary = Color(0xFFFFFFFF),
    primaryContainer = Color(0xFFD1E4FF),
    onPrimaryContainer = Color(0xFF001D36),
    secondary = Color(0xFF6B5D3F),
    secondaryContainer = Color(0xFFF4E1BB),
    onSecondaryContainer = Color(0xFF241A04),
    tertiary = Color(0xFF7B5266),
    background = Color(0xFFFBF8F3),
    surface = Color(0xFFFBF8F3),
)

private val DarkColors = darkColorScheme(
    primary = Color(0xFF9FCAFF),
    onPrimary = Color(0xFF003258),
    primaryContainer = Color(0xFF194975),
    onPrimaryContainer = Color(0xFFD1E4FF),
    secondary = Color(0xFFD7C5A0),
    secondaryContainer = Color(0xFF524629),
    onSecondaryContainer = Color(0xFFF4E1BB),
    tertiary = Color(0xFFEBB8CF),
    background = Color(0xFF131313),
    surface = Color(0xFF131313),
)

/** Code and tool output. */
val CodeFont = FontFamily.Monospace

@Composable
fun HalTheme(dark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    val context = LocalContext.current
    val colors = when {
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.S ->
            if (dark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
        dark -> DarkColors
        else -> LightColors
    }
    MaterialTheme(colorScheme = colors, content = content)
}
