package com.halicarnassus.android.ui

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toArgb

/**
 * Converts a Compose [Color] (`0xAARRGGBB`) to the `0xRRGGBBAA` wire/core
 * format used by `HalClient.setTheme` and desktop `src/ui/theme.rs`.
 */
fun Color.toRgbaUInt(): UInt {
    val argb = toArgb().toUInt()
    return ((argb and 0x00FF_FFFFu) shl 8) or (argb shr 24)
}

/** Converts a `0xRRGGBBAA` color from `mobile/core` into a Compose [Color]. */
fun UInt.rgbaToComposeColor(): Color {
    val argb = ((this and 0xFFu) shl 24) or (this shr 8)
    return Color(argb.toInt())
}

private val DarkSyntaxTokens: Map<String, UInt> = mapOf(
    "syntax-comment" to 0x6f7280ffu,
    "syntax-keyword" to 0xc099ffffu,
    "syntax-operator" to 0x89ddffffu,
    "syntax-string" to 0x9ece6affu,
    "syntax-number" to 0xff9e64ffu,
    "syntax-constant" to 0xff9e64ffu,
    "syntax-function" to 0x82aaffffu,
    "syntax-type" to 0x4fd6beffu,
    "syntax-tag" to 0xff757fffu,
    "syntax-attribute" to 0xffc777ffu,
    "syntax-variable" to 0xe0af68ffu,
)

private val LightSyntaxTokens: Map<String, UInt> = mapOf(
    "syntax-comment" to 0x8f8676ffu,
    "syntax-keyword" to 0x7c3aedffu,
    "syntax-operator" to 0x0369a1ffu,
    "syntax-string" to 0x2e7d32ffu,
    "syntax-number" to 0xc2410cffu,
    "syntax-constant" to 0xc2410cffu,
    "syntax-function" to 0x1d4ed8ffu,
    "syntax-type" to 0x0f766effu,
    "syntax-tag" to 0xbe123cffu,
    "syntax-attribute" to 0xa16207ffu,
    "syntax-variable" to 0x9a3412ffu,
)

private val DarkAnsiTokens: Map<String, UInt> = mapOf(
    "ansi-0" to 0x1f1f23ffu,
    "ansi-1" to 0xf87171ffu,
    "ansi-2" to 0x4ade80ffu,
    "ansi-3" to 0xfbbf24ffu,
    "ansi-4" to 0x60a5faffu,
    "ansi-5" to 0xc084fcffu,
    "ansi-6" to 0x2dd4bfffu,
    "ansi-7" to 0xd4d4d8ffu,
    "ansi-8" to 0x6b6b76ffu,
    "ansi-9" to 0xfca5a5ffu,
    "ansi-10" to 0x86efacffu,
    "ansi-11" to 0xfde68affu,
    "ansi-12" to 0x93c5fdffu,
    "ansi-13" to 0xd8b4feffu,
    "ansi-14" to 0x5eead4ffu,
    "ansi-15" to 0xfafafaffu,
)

private val LightAnsiTokens: Map<String, UInt> = mapOf(
    "ansi-0" to 0x2e2a22ffu,
    "ansi-1" to 0xc62828ffu,
    "ansi-2" to 0x2e7d32ffu,
    "ansi-3" to 0x9a6700ffu,
    "ansi-4" to 0x1d5fd0ffu,
    "ansi-5" to 0x8e3fc4ffu,
    "ansi-6" to 0x0f7b8affu,
    "ansi-7" to 0x7d7566ffu,
    "ansi-8" to 0x5f584bffu,
    "ansi-9" to 0xe0453affu,
    "ansi-10" to 0x3d9a46ffu,
    "ansi-11" to 0xb7791fffu,
    "ansi-12" to 0x3b82f6ffu,
    "ansi-13" to 0xa855f7ffu,
    "ansi-14" to 0x0891b2ffu,
    "ansi-15" to 0x48423affu,
)

/**
 * Full 60-token theme table (`0xRRGGBBAA`) matching desktop `src/ui/theme.rs`
 * and `plugins/themes/src/lib.rs`, ready to pass to `HalClient.setTheme`.
 */
fun HalColors.toPluginThemeTokens(): Map<String, UInt> = buildMap(60) {
    put("app-bg", appBg.toRgbaUInt())
    put("sidebar-bg", sidebarBg.toRgbaUInt())
    put("surface", surface.toRgbaUInt())
    put("surface-raised", surfaceRaised.toRgbaUInt())
    put("surface-hover", surfaceHover.toRgbaUInt())
    put("code-bg", codeBg.toRgbaUInt())
    put("user-bubble", userBubble.toRgbaUInt())

    put("border", border.toRgbaUInt())
    put("border-strong", borderStrong.toRgbaUInt())
    put("divider", border.toRgbaUInt())

    put("text", text.toRgbaUInt())
    put("text-muted", textMuted.toRgbaUInt())
    put("text-faint", textFaint.toRgbaUInt())

    put("accent", accent.toRgbaUInt())
    put("accent-hover", accentHover.toRgbaUInt())
    put("accent-soft", accentSoft.toRgbaUInt())
    put("selection", selection.toRgbaUInt())

    put("success", success.toRgbaUInt())
    put("danger", danger.toRgbaUInt())
    put("danger-soft", dangerSoft.toRgbaUInt())
    put("warning", warning.toRgbaUInt())
    put("warning-soft", warningSoft.toRgbaUInt())
    put("info", info.toRgbaUInt())

    put("diff-add-bg", diffAddBg.toRgbaUInt())
    put("diff-del-bg", diffDelBg.toRgbaUInt())

    series.forEachIndexed { index, color ->
        put("series-${index + 1}", color.toRgbaUInt())
    }

    if (isLight) {
        putAll(LightSyntaxTokens)
        putAll(LightAnsiTokens)
    } else {
        putAll(DarkSyntaxTokens)
        putAll(DarkAnsiTokens)
        // Glass uses a translucent black for terminal cells (`plugins/themes/src/lib.rs`).
        if (canvasGradientTop != null) {
            put("ansi-0", 0x00000047u)
        }
    }
}
