package com.halicarnassus.android.ui

import android.content.Context
import android.text.format.DateFormat
import androidx.core.content.edit
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** Theme choices offered in Settings → Appearance. System is the default. */
enum class HalThemeChoice(val id: String) {
    SYSTEM("system"),
    DARK("dark"),
    LIGHT("light"),
    OLED("oled"),
    GLASS("glass");

    companion object {
        fun fromId(id: String?): HalThemeChoice = entries.firstOrNull { it.id == id } ?: SYSTEM
    }
}

/**
 * Text size presets offered in Settings → Appearance. Multiplied onto Android's
 * system fontScale so every text style (typography, markdown, code) scales uniformly
 * while still honoring system accessibility settings.
 */
enum class HalFontScale(val id: String, val scale: Float) {
    COMPACT("compact", 0.80f),
    SMALL("small", 0.88f),
    MEDIUM("medium", 0.94f),
    LARGE("large", 1.00f),
    EXTRA_LARGE("xl", 1.12f);

    companion object {
        fun fromId(id: String?): HalFontScale = entries.firstOrNull { it.id == id } ?: MEDIUM
    }
}

/** Persists the user's local Appearance choices across app restarts. */
class ThemeStore(context: Context) {
    private val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    private val _choice = MutableStateFlow(HalThemeChoice.fromId(prefs.getString(KEY_THEME, null)))
    val choice: StateFlow<HalThemeChoice> = _choice.asStateFlow()

    private val _fontScale = MutableStateFlow(HalFontScale.fromId(prefs.getString(KEY_FONT_SCALE, null)))
    val fontScale: StateFlow<HalFontScale> = _fontScale.asStateFlow()

    fun set(next: HalThemeChoice) {
        if (_choice.value == next) return
        _choice.value = next
        prefs.edit { putString(KEY_THEME, next.id) }
    }

    fun setFontScale(next: HalFontScale) {
        if (_fontScale.value == next) return
        _fontScale.value = next
        prefs.edit { putString(KEY_FONT_SCALE, next.id) }
    }

    private companion object {
        const val PREFS = "hal_appearance"
        const val KEY_THEME = "theme"
        const val KEY_FONT_SCALE = "font_scale"
    }
}

/** Hali semantic color tokens, mirroring desktop `src/ui/theme.rs` and `plugins/themes`. */
@Immutable
data class HalColors(
    val isLight: Boolean,
    val appBg: Color,
    val sidebarBg: Color,
    val surface: Color,
    val surfaceRaised: Color,
    val surfaceHover: Color,
    val codeBg: Color,
    val userBubble: Color,
    val border: Color,
    val borderStrong: Color,
    val text: Color,
    val textMuted: Color,
    val textFaint: Color,
    val accent: Color,
    val accentHover: Color,
    val accentSoft: Color,
    val selection: Color,
    val success: Color,
    val danger: Color,
    val dangerSoft: Color,
    val warning: Color,
    val warningSoft: Color,
    val info: Color,
    val diffAddBg: Color,
    val diffDelBg: Color,
    val series: List<Color>,
    val canvasGradientTop: Color? = null,
    val canvasGradientBottom: Color? = null,
    /** A diff's added and removed lines' text: darker than [success] and [danger] where those are too light to read on [codeBg]. */
    val diffAddText: Color = success,
    val diffDelText: Color = danger,
) {
    /** Opaque raised surface for menus, dialogs, and bottom sheets. */
    val menuBg: Color get() = surfaceRaised.compositeOver(appBg)

    /** Opaque composites for tinted cards so scrolling text never bleeds through. */
    val accentCardBg: Color get() = accentSoft.compositeOver(appBg)
    val warningCardBg: Color get() = warningSoft.compositeOver(appBg)
    val dangerCardBg: Color get() = dangerSoft.compositeOver(appBg)
    val surfaceOpaque: Color get() = surface.compositeOver(appBg)

    /** A thread that asked the user a question: the rose series color, as the Mac's sidebar marks it. */
    val asked: Color get() = series[5]

    /** Cached vertical canvas gradient for Glass themes, avoiding per-recomposition Brush allocations. */
    val canvasGradientBrush: Brush? = if (canvasGradientTop != null && canvasGradientBottom != null) {
        Brush.verticalGradient(listOf(canvasGradientTop, canvasGradientBottom))
    } else {
        null
    }
}

private val DarkSeries = listOf(
    Color(0xFF6EA8FE),
    Color(0xFFA3E635),
    Color(0xFFC084FC),
    Color(0xFFFBBF24),
    Color(0xFF4ADE80),
    Color(0xFFF472B6),
    Color(0xFF2DD4BF),
    Color(0xFF94A3B8),
)

private val LightSeries = listOf(
    Color(0xFF2563EB),
    Color(0xFF65A30D),
    Color(0xFF9333EA),
    Color(0xFFD97706),
    Color(0xFF16A34A),
    Color(0xFFDB2777),
    Color(0xFF0D9488),
    Color(0xFF64748B),
)

/** Neutral zinc surfaces with a sand accent (`src/ui/theme.rs`). */
val DarkHalColors = HalColors(
    isLight = false,
    appBg = Color(0xFF0E0E10),
    sidebarBg = Color(0xFF131315),
    surface = Color(0xFF18181B),
    surfaceRaised = Color(0xFF1F1F23),
    surfaceHover = Color(0xFF26262B),
    codeBg = Color(0xFF141417),
    userBubble = Color(0xFF232328),
    border = Color(0xFF26262B),
    borderStrong = Color(0xFF34343B),
    text = Color(0xFFE7E7EA),
    textMuted = Color(0xFFA1A1AA),
    textFaint = Color(0xFF6B6B76),
    accent = Color(0xFFD8BC8C),
    accentHover = Color(0xFFE4CDA5),
    accentSoft = Color(0x2AD8BC8C),
    selection = Color(0x3DD8BC8C),
    success = Color(0xFF4ADE80),
    danger = Color(0xFFF87171),
    dangerSoft = Color(0x20F87171),
    warning = Color(0xFFFBBF24),
    warningSoft = Color(0x18FBBF24),
    info = Color(0xFF7DD3FC),
    diffAddBg = Color(0x184ADE80),
    diffDelBg = Color(0x18F87171),
    series = DarkSeries,
)

/** Warm parchment and cream with bronze-sand accent (`plugins/themes/src/lib.rs` LIGHT). */
val LightHalColors = HalColors(
    isLight = true,
    appBg = Color(0xFFF6F1E4),
    sidebarBg = Color(0xFFEDE6D6),
    surface = Color(0xFFEBE4D3),
    surfaceRaised = Color(0xFFE6DECC),
    surfaceHover = Color(0xFFDFD6C2),
    codeBg = Color(0xFFF1EBDD),
    userBubble = Color(0xFFEAE2D0),
    border = Color(0xFFDBD2BD),
    borderStrong = Color(0xFFCBC0A8),
    text = Color(0xFF2E2A22),
    textMuted = Color(0xFF5F584B),
    textFaint = Color(0xFF8F8676),
    accent = Color(0xFF8B6B3D),
    accentHover = Color(0xFF765A32),
    accentSoft = Color(0x248B6B3D),
    selection = Color(0x338B6B3D),
    success = Color(0xFF16A34A),
    danger = Color(0xFFDC2626),
    dangerSoft = Color(0x14DC2626),
    warning = Color(0xFFB45309),
    warningSoft = Color(0x1FF59E0B),
    info = Color(0xFF0369A1),
    diffAddBg = Color(0x1C16A34A),
    diffDelBg = Color(0x1CDC2626),
    series = LightSeries,
    diffAddText = Color(0xFF166534),
    diffDelText = Color(0xFFB91C1C),
)

/** Pure black backgrounds for OLED screens (`plugins/themes/src/lib.rs` OLED). */
val OledHalColors = DarkHalColors.copy(
    appBg = Color(0xFF000000),
    sidebarBg = Color(0xFF000000),
    surface = Color(0xFF0B0B0C),
    surfaceRaised = Color(0xFF151517),
    surfaceHover = Color(0xFF1D1D20),
    codeBg = Color(0xFF000000),
    userBubble = Color(0xFF161618),
    border = Color(0xFF1F1F23),
    borderStrong = Color(0xFF2E2E33),
)

/**
 * Cool frosted slate (`plugins/themes/src/lib.rs` GLASS): keeps Glass's exact
 * translucent white/black overlays over an opaque slate backdrop anchored on
 * its preview colors (`#2A2D3A` / `#23252F`).
 */
val GlassHalColors = DarkHalColors.copy(
    appBg = Color(0xFF23252F),
    sidebarBg = Color(0xFF1E2029),
    surface = Color(0x0FFFFFFF),
    surfaceRaised = Color(0xE6353845),
    surfaceHover = Color(0x17FFFFFF),
    codeBg = Color(0x21000000),
    userBubble = Color(0x14FFFFFF),
    border = Color(0x1CFFFFFF),
    borderStrong = Color(0x29FFFFFF),
    text = Color(0xFFF2F2F5),
    textMuted = Color(0xFFC3C5CF),
    textFaint = Color(0xFF9699A8),
    accent = Color(0xFFDFC69A),
    accentHover = Color(0xFFEBD6B2),
    accentSoft = Color(0x33DFC69A),
    selection = Color(0x4DDFC69A),
    canvasGradientTop = Color(0xFF2A2D3A),
    canvasGradientBottom = Color(0xFF1B1D26),
)

private fun HalColors.toMaterialColorScheme(): ColorScheme {
    val primaryContainer = accentCardBg
    val tertiaryContainer = warningCardBg
    val errorContainer = dangerCardBg
    val surfaceDefault = surfaceOpaque
    val surfaceHighest = surfaceHover.compositeOver(appBg)
    return if (isLight) {
        lightColorScheme(
            primary = accent,
            onPrimary = appBg,
            primaryContainer = primaryContainer,
            onPrimaryContainer = text,
            secondary = textMuted,
            onSecondary = appBg,
            secondaryContainer = menuBg,
            onSecondaryContainer = text,
            tertiary = info,
            onTertiary = appBg,
            tertiaryContainer = tertiaryContainer,
            onTertiaryContainer = text,
            background = appBg,
            onBackground = text,
            surface = appBg,
            onSurface = text,
            surfaceVariant = surfaceDefault,
            onSurfaceVariant = textMuted,
            surfaceContainerLowest = codeBg.compositeOver(appBg),
            surfaceContainerLow = sidebarBg,
            surfaceContainer = surfaceDefault,
            surfaceContainerHigh = menuBg,
            surfaceContainerHighest = surfaceHighest,
            outline = borderStrong,
            outlineVariant = border,
            error = danger,
            onError = appBg,
            errorContainer = errorContainer,
            onErrorContainer = danger,
            scrim = Color(0x80000000),
            // Snackbars and other inverse surfaces: never Material's baseline purple.
            inverseSurface = text,
            inverseOnSurface = appBg,
            inversePrimary = DarkHalColors.accent,
        )
    } else {
        darkColorScheme(
            primary = accent,
            onPrimary = appBg,
            primaryContainer = primaryContainer,
            onPrimaryContainer = text,
            secondary = textMuted,
            onSecondary = appBg,
            secondaryContainer = menuBg,
            onSecondaryContainer = text,
            tertiary = info,
            onTertiary = appBg,
            tertiaryContainer = tertiaryContainer,
            onTertiaryContainer = text,
            background = appBg,
            onBackground = text,
            surface = appBg,
            onSurface = text,
            surfaceVariant = surfaceDefault,
            onSurfaceVariant = textMuted,
            surfaceContainerLowest = codeBg.compositeOver(appBg),
            surfaceContainerLow = sidebarBg,
            surfaceContainer = surfaceDefault,
            surfaceContainerHigh = menuBg,
            surfaceContainerHighest = surfaceHighest,
            outline = borderStrong,
            outlineVariant = border,
            error = danger,
            onError = appBg,
            errorContainer = errorContainer,
            onErrorContainer = danger,
            scrim = Color(0x80000000),
            inverseSurface = Color(0xFFEDE6D6),
            inverseOnSurface = Color(0xFF18181B),
            inversePrimary = Color(0xFF765A32),
        )
    }
}

/** Code, tool summaries, branch names, and pairing digits. */
val CodeFont = FontFamily.Monospace

/** Hali's mobile type scale on Android's system font. */
val HalTypography = Typography(
    displayMedium = TextStyle(
        fontFamily = CodeFont,
        fontWeight = FontWeight.SemiBold,
        fontSize = 38.sp,
        lineHeight = 46.sp,
        letterSpacing = 2.sp,
    ),
    headlineMedium = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.SemiBold,
        fontSize = 24.sp,
        lineHeight = 30.sp,
        letterSpacing = (-0.3).sp,
    ),
    headlineSmall = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.SemiBold,
        fontSize = 22.sp,
        lineHeight = 28.sp,
        letterSpacing = (-0.2).sp,
    ),
    titleLarge = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.SemiBold,
        fontSize = 20.sp,
        lineHeight = 26.sp,
        letterSpacing = (-0.2).sp,
    ),
    titleMedium = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.SemiBold,
        fontSize = 18.sp,
        lineHeight = 24.sp,
        letterSpacing = (-0.1).sp,
    ),
    titleSmall = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.Medium,
        fontSize = 16.5.sp,
        lineHeight = 22.sp,
    ),
    bodyLarge = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.Normal,
        fontSize = 17.sp,
        lineHeight = 24.5.sp,
    ),
    bodyMedium = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.Normal,
        fontSize = 15.5.sp,
        lineHeight = 21.5.sp,
    ),
    bodySmall = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.Normal,
        fontSize = 14.5.sp,
        lineHeight = 20.sp,
    ),
    labelLarge = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.Medium,
        fontSize = 15.5.sp,
        lineHeight = 21.sp,
    ),
    labelMedium = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.Medium,
        fontSize = 14.sp,
        lineHeight = 19.sp,
        letterSpacing = 0.1.sp,
    ),
    labelSmall = TextStyle(
        fontFamily = FontFamily.Default,
        fontWeight = FontWeight.Medium,
        fontSize = 13.sp,
        lineHeight = 17.sp,
        letterSpacing = 0.2.sp,
    ),
)

/**
 * Corner radius scale matching desktop `plugins/sdk/src/ui.rs` (`1 px` = `1.dp`).
 *
 * Five numeric steps cover every rectangular surface in the app, plus full-round
 * (`CircleShape`) reserved for true pills, circles, status dots, switches, and
 * floating capsules:
 * - [badge] (`4.dp`): compact status/metadata badges, inline tags, skeleton bars, swatches.
 * - [item] (`6.dp`): menu items inside [menu] (`10 - 4 = 6`), segmented-control segments
 *   inside [control] (`8 - 2 = 6`), compact borderless triggers, tooltips, nested icon tiles.
 * - [control] / [card] (`8.dp`): workhorse radius for buttons, inputs, search fields,
 *   filter/choice/picker chips, selectable rows, segmented tracks, and leaf content cards.
 * - [menu] (`10.dp`): floating popovers, dialogs, and container/callout cards wrapping
 *   [control] buttons/options (`PermissionCard`, `QuestionCard`, `ConfirmCode`, outbox card).
 * - [sheet] (`16.dp`): bottom-sheet top corners, floating composer card, and user message
 *   bubbles (matching desktop `plugins/composer` and `plugins/conversation`).
 */
@Immutable
object HalRadii {
    val badge: Dp = 4.dp
    val item: Dp = 6.dp
    val control: Dp = 8.dp
    val card: Dp = 8.dp
    val menu: Dp = 10.dp
    val sheet: Dp = 16.dp

    /** Radius for square icon/avatar tiles snapped to the scale. */
    fun iconFor(size: Dp): Dp = when {
        size <= 20.dp -> badge
        size <= 36.dp -> item
        size <= 56.dp -> control
        else -> sheet
    }
}

/** Pre-allocated shapes built strictly from [HalRadii] so composables never hard-code radii. */
@Immutable
object HalShapeTokens {
    val badge: RoundedCornerShape = RoundedCornerShape(HalRadii.badge)
    val item: RoundedCornerShape = RoundedCornerShape(HalRadii.item)
    val control: RoundedCornerShape = RoundedCornerShape(HalRadii.control)
    val card: RoundedCornerShape = control
    val tabTop: RoundedCornerShape = RoundedCornerShape(topStart = HalRadii.control, topEnd = HalRadii.control)
    val menu: RoundedCornerShape = RoundedCornerShape(HalRadii.menu)
    val sheetTop: RoundedCornerShape = RoundedCornerShape(topStart = HalRadii.sheet, topEnd = HalRadii.sheet)
    val composer: RoundedCornerShape = RoundedCornerShape(HalRadii.sheet)
    val bubble: RoundedCornerShape = composer
    val pill: RoundedCornerShape = CircleShape

    /** Rounded square shape for avatars and app-icon tiles snapped to [HalRadii]. */
    fun iconFor(size: Dp): RoundedCornerShape = when (HalRadii.iconFor(size)) {
        HalRadii.badge -> badge
        HalRadii.item -> item
        HalRadii.control -> control
        else -> composer
    }
}

/** Disciplined radius ladder matching desktop `plugins/sdk/src/ui.rs` and `conversation`. */
val HalShapes = Shapes(
    extraSmall = HalShapeTokens.badge,
    small = HalShapeTokens.item,
    medium = HalShapeTokens.control,
    large = HalShapeTokens.menu,
    extraLarge = HalShapeTokens.composer,
)

val LocalHalColors = staticCompositionLocalOf { DarkHalColors }

object HalTheme {
    val colors: HalColors
        @Composable
        @ReadOnlyComposable
        get() = LocalHalColors.current

    val radii: HalRadii = HalRadii
    val shapes: HalShapeTokens = HalShapeTokens
}

/** Root canvas background: solid `app-bg` on standard themes, frosted slate gradient on Glass. */
fun Modifier.halCanvasBackground(colors: HalColors): Modifier {
    val brush = colors.canvasGradientBrush
    return if (brush != null) {
        background(brush)
    } else {
        background(colors.appBg)
    }
}

@Composable
fun HalTheme(
    choice: HalThemeChoice = HalThemeChoice.SYSTEM,
    fontScale: HalFontScale = HalFontScale.MEDIUM,
    content: @Composable () -> Unit,
) {
    val systemDark = isSystemInDarkTheme()
    val halColors = when (choice) {
        HalThemeChoice.SYSTEM -> if (systemDark) DarkHalColors else LightHalColors
        HalThemeChoice.DARK -> DarkHalColors
        HalThemeChoice.LIGHT -> LightHalColors
        HalThemeChoice.OLED -> OledHalColors
        HalThemeChoice.GLASS -> GlassHalColors
    }
    val context = LocalContext.current
    val animatorScaleEnabled = rememberAnimatorScaleEnabled()
    var is24Hour by remember(context) { mutableStateOf(DateFormat.is24HourFormat(context)) }
    val lifecycleOwner = LocalLifecycleOwner.current
    DisposableEffect(lifecycleOwner, context) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                is24Hour = DateFormat.is24HourFormat(context)
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }
    val baseDensity = LocalDensity.current
    val scaledDensity = remember(baseDensity, fontScale) {
        Density(
            density = baseDensity.density,
            fontScale = baseDensity.fontScale * fontScale.scale,
        )
    }
    CompositionLocalProvider(
        LocalDensity provides scaledDensity,
        LocalHalColors provides halColors,
        LocalContentColor provides halColors.text,
        LocalAnimatorScaleEnabled provides animatorScaleEnabled,
        LocalIs24HourFormat provides is24Hour,
    ) {
        MaterialTheme(
            colorScheme = halColors.toMaterialColorScheme(),
            typography = HalTypography,
            shapes = HalShapes,
            content = content,
        )
    }
}
