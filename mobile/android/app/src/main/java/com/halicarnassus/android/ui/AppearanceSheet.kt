package com.halicarnassus.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.R

/** Swatches for a mini desktop-style theme preview card (`plugins/themes/src/lib.rs`). */
private data class ThemePreviewPalette(
    val appBg: Color,
    val sidebarBg: Color,
    val surface: Color,
    val border: Color,
    val text: Color,
    val textMuted: Color,
    val accent: Color,
)

private val DarkPreview = ThemePreviewPalette(
    appBg = Color(0xFF0E0E10),
    sidebarBg = Color(0xFF131315),
    surface = Color(0xFF18181B),
    border = Color(0xFF26262B),
    text = Color(0xFFE7E7EA),
    textMuted = Color(0xFFA1A1AA),
    accent = Color(0xFFD8BC8C),
)

private val LightPreview = ThemePreviewPalette(
    appBg = Color(0xFFF6F1E4),
    sidebarBg = Color(0xFFEDE6D6),
    surface = Color(0xFFEBE4D3),
    border = Color(0xFFDBD2BD),
    text = Color(0xFF2E2A22),
    textMuted = Color(0xFF5F584B),
    accent = Color(0xFF8B6B3D),
)

private val OledPreview = ThemePreviewPalette(
    appBg = Color(0xFF000000),
    sidebarBg = Color(0xFF000000),
    surface = Color(0xFF0B0B0C),
    border = Color(0xFF1F1F23),
    text = Color(0xFFE7E7EA),
    textMuted = Color(0xFFA1A1AA),
    accent = Color(0xFFD8BC8C),
)

private val GlassPreview = ThemePreviewPalette(
    appBg = Color(0xFF2A2D3A),
    sidebarBg = Color(0xFF23252F),
    surface = Color(0xFF343744),
    border = Color(0xFF4A4D5C),
    text = Color(0xFFF2F2F5),
    textMuted = Color(0xFFC3C5CF),
    accent = Color(0xFFDFC69A),
)

/** Theme, text size, and app icon picker modeled on desktop Settings → Appearance. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AppearanceSheet(
    choice: HalThemeChoice,
    onSelect: (HalThemeChoice) -> Unit,
    fontScale: HalFontScale,
    onSelectFontScale: (HalFontScale) -> Unit,
    appIcon: HalAppIcon,
    onSelectAppIcon: (HalAppIcon) -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = HalTheme.colors
    @Suppress("DEPRECATION")
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = colors.menuBg,
        contentColor = colors.text,
        shape = RoundedCornerShape(topStart = 16.dp, topEnd = 16.dp),
        dragHandle = {
            BottomSheetDefaults.DragHandle(color = colors.borderStrong)
        },
    ) {
        Column(
            Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp)
                .padding(bottom = 20.dp)
                .navigationBarsPadding(),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                stringResource(R.string.appearance_title),
                style = MaterialTheme.typography.titleLarge,
                color = colors.text,
            )
            AppearanceContent(
                choice = choice,
                onSelect = onSelect,
                fontScale = fontScale,
                onSelectFontScale = onSelectFontScale,
                appIcon = appIcon,
                onSelectAppIcon = onSelectAppIcon,
            )
        }
    }
}

/** Shared Text size + Theme + App icon picker body used by both [AppearanceSheet] and [SettingsScreen]. */
@Composable
fun AppearanceContent(
    choice: HalThemeChoice,
    onSelect: (HalThemeChoice) -> Unit,
    fontScale: HalFontScale,
    onSelectFontScale: (HalFontScale) -> Unit,
    appIcon: HalAppIcon,
    onSelectAppIcon: (HalAppIcon) -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val pickFont: (HalFontScale) -> Unit = { next ->
        if (next != fontScale) HalHaptics.click(view)
        onSelectFontScale(next)
    }
    val pickTheme: (HalThemeChoice) -> Unit = { next ->
        if (next != choice) HalHaptics.click(view)
        onSelect(next)
    }
    val pickIcon: (HalAppIcon) -> Unit = { next ->
        if (next != appIcon) HalHaptics.confirm(view)
        onSelectAppIcon(next)
    }
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        FontSizePicker(
            selected = fontScale,
            onSelect = pickFont,
        )
        Text(
            stringResource(R.string.appearance_theme_heading),
            style = MaterialTheme.typography.labelMedium,
            color = colors.textFaint,
            modifier = Modifier.padding(top = 8.dp),
        )
        Column(
            Modifier.fillMaxWidth().selectableGroup(),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            ThemeOptionCard(
                name = stringResource(R.string.theme_system),
                description = stringResource(R.string.theme_system_desc),
                selected = choice == HalThemeChoice.SYSTEM,
                onClick = { pickTheme(HalThemeChoice.SYSTEM) },
                preview = { SystemMiniPreview() },
            )
            ThemeOptionCard(
                name = stringResource(R.string.theme_dark),
                description = stringResource(R.string.theme_dark_desc),
                selected = choice == HalThemeChoice.DARK,
                onClick = { pickTheme(HalThemeChoice.DARK) },
                preview = { ThemeMiniPreview(DarkPreview) },
            )
            ThemeOptionCard(
                name = stringResource(R.string.theme_light),
                description = stringResource(R.string.theme_light_desc),
                selected = choice == HalThemeChoice.LIGHT,
                onClick = { pickTheme(HalThemeChoice.LIGHT) },
                preview = { ThemeMiniPreview(LightPreview) },
            )
            ThemeOptionCard(
                name = stringResource(R.string.theme_oled),
                description = stringResource(R.string.theme_oled_desc),
                selected = choice == HalThemeChoice.OLED,
                onClick = { pickTheme(HalThemeChoice.OLED) },
                preview = { ThemeMiniPreview(OledPreview) },
            )
            ThemeOptionCard(
                name = stringResource(R.string.theme_glass),
                description = stringResource(R.string.theme_glass_desc),
                selected = choice == HalThemeChoice.GLASS,
                onClick = { pickTheme(HalThemeChoice.GLASS) },
                preview = { ThemeMiniPreview(GlassPreview) },
            )
        }
        Text(
            stringResource(R.string.appearance_icon_heading),
            style = MaterialTheme.typography.labelMedium,
            color = colors.textFaint,
            modifier = Modifier.padding(top = 10.dp),
        )
        AppIconGrid(
            selected = appIcon,
            onSelect = pickIcon,
        )
        Text(
            stringResource(R.string.appearance_icon_note),
            style = MaterialTheme.typography.bodySmall,
            color = colors.textFaint,
        )
    }
}

@Composable
private fun FontSizePicker(
    selected: HalFontScale,
    onSelect: (HalFontScale) -> Unit,
) {
    val colors = HalTheme.colors
    val density = LocalDensity.current
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(
            Modifier.fillMaxWidth().padding(top = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                stringResource(R.string.appearance_font_heading),
                style = MaterialTheme.typography.labelMedium,
                color = colors.textFaint,
            )
            Text(
                "${fontScaleName(selected)} · ${(selected.scale * 100).toInt()}%",
                style = MaterialTheme.typography.labelMedium,
                color = colors.textMuted,
            )
        }
        Surface(
            color = colors.surfaceOpaque,
            shape = RoundedCornerShape(10.dp),
            border = BorderStroke(1.dp, colors.border),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .selectableGroup()
                    .padding(4.dp),
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                HalFontScale.entries.forEachIndexed { index, preset ->
                    val isSelected = preset == selected
                    val shape = RoundedCornerShape(7.dp)
                    val fullName = fontScaleName(preset)
                    val stepDp = (11.5f + index * 1.1f).dp
                    Box(
                        Modifier
                            .weight(1f)
                            .heightIn(min = 38.dp)
                            .clip(shape)
                            .background(if (isSelected) colors.accentSoft else Color.Transparent)
                            .then(if (isSelected) Modifier.border(1.dp, colors.accent, shape) else Modifier)
                            .selectable(
                                selected = isSelected,
                                role = Role.RadioButton,
                                onClick = { onSelect(preset) },
                            )
                            .semantics { contentDescription = fullName },
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            fontScaleShort(preset),
                            fontSize = with(density) { stepDp.toSp() },
                            fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Medium,
                            color = if (isSelected) colors.text else colors.textMuted,
                            maxLines = 1,
                        )
                    }
                }
            }
        }
        // Live preview card so the user sees the chosen text size immediately.
        Surface(
            color = colors.surfaceOpaque,
            shape = RoundedCornerShape(10.dp),
            border = BorderStroke(1.dp, colors.border),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(
                Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 10.dp),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        stringResource(R.string.font_preview_title),
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.SemiBold,
                        color = colors.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Spacer(Modifier.width(8.dp))
                    Text(
                        stringResource(R.string.font_preview_meta),
                        style = MaterialTheme.typography.bodySmall,
                        color = colors.textFaint,
                        maxLines = 1,
                    )
                }
                Text(
                    stringResource(R.string.font_preview_body),
                    style = MaterialTheme.typography.bodyLarge,
                    color = colors.textMuted,
                )
            }
        }
    }
}

@Composable
private fun fontScaleName(scale: HalFontScale): String = stringResource(
    when (scale) {
        HalFontScale.COMPACT -> R.string.font_compact
        HalFontScale.SMALL -> R.string.font_small
        HalFontScale.MEDIUM -> R.string.font_medium
        HalFontScale.LARGE -> R.string.font_large
        HalFontScale.EXTRA_LARGE -> R.string.font_xl
    },
)

@Composable
private fun fontScaleShort(scale: HalFontScale): String = stringResource(
    when (scale) {
        HalFontScale.COMPACT -> R.string.font_compact_short
        HalFontScale.SMALL -> R.string.font_small_short
        HalFontScale.MEDIUM -> R.string.font_medium_short
        HalFontScale.LARGE -> R.string.font_large_short
        HalFontScale.EXTRA_LARGE -> R.string.font_xl_short
    },
)

@Composable
private fun AppIconGrid(
    selected: HalAppIcon,
    onSelect: (HalAppIcon) -> Unit,
) {
    val rows = HalAppIcon.entries.chunked(4)
    Column(
        Modifier.fillMaxWidth().selectableGroup(),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        rows.forEach { row ->
            Row(
                Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                row.forEach { icon ->
                    AppIconTile(
                        icon = icon,
                        selected = icon == selected,
                        onClick = { onSelect(icon) },
                        modifier = Modifier.weight(1f),
                    )
                }
                repeat(4 - row.size) {
                    Spacer(Modifier.weight(1f))
                }
            }
        }
    }
}

@Composable
private fun AppIconTile(
    icon: HalAppIcon,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = HalTheme.colors
    val shape = RoundedCornerShape(8.dp)
    Surface(
        color = if (selected) colors.accentSoft else Color.Transparent,
        shape = shape,
        border = BorderStroke(1.dp, if (selected) colors.accent else colors.border),
        modifier = modifier
            .clip(shape)
            .selectable(selected = selected, role = Role.RadioButton, onClick = onClick),
    ) {
        Column(
            Modifier.padding(horizontal = 4.dp, vertical = 10.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            HalAppIconArtwork(
                icon = icon,
                size = 50.dp,
                cornerRadius = 12.dp,
            )
            Text(
                stringResource(icon.labelRes),
                style = MaterialTheme.typography.labelSmall,
                color = if (selected) colors.text else colors.textMuted,
                textAlign = TextAlign.Center,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun ThemeOptionCard(
    name: String,
    description: String,
    selected: Boolean,
    onClick: () -> Unit,
    preview: @Composable () -> Unit,
) {
    val colors = HalTheme.colors
    Surface(
        color = if (selected) colors.accentSoft else Color.Transparent,
        shape = RoundedCornerShape(8.dp),
        border = BorderStroke(1.dp, if (selected) colors.accent else colors.border),
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .selectable(selected = selected, role = Role.RadioButton, onClick = onClick),
    ) {
        Row(
            Modifier.padding(10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            preview()
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(name, style = MaterialTheme.typography.titleSmall, color = colors.text)
                Text(description, style = MaterialTheme.typography.bodySmall, color = colors.textMuted)
            }
            if (selected) {
                Icon(
                    Icons.Outlined.Check,
                    contentDescription = null,
                    modifier = Modifier.size(18.dp),
                    tint = colors.accent,
                )
            }
        }
    }
}

@Composable
private fun ThemeMiniPreview(p: ThemePreviewPalette) {
    val colors = HalTheme.colors
    Row(
        Modifier
            .width(76.dp)
            .height(50.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(p.appBg)
            .border(1.dp, colors.borderStrong, RoundedCornerShape(6.dp)),
    ) {
        Column(
            Modifier
                .width(21.dp)
                .fillMaxHeight()
                .background(p.sidebarBg)
                .padding(5.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Box(Modifier.width(10.dp).height(3.dp).clip(RoundedCornerShape(2.dp)).background(p.textMuted))
            Box(Modifier.width(8.dp).height(3.dp).clip(RoundedCornerShape(2.dp)).background(p.textMuted.copy(alpha = 0.6f)))
        }
        Box(Modifier.width(1.dp).fillMaxHeight().background(p.border))
        Column(
            Modifier.weight(1f).fillMaxHeight().padding(5.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Box(Modifier.width(34.dp).height(3.5.dp).clip(RoundedCornerShape(2.dp)).background(p.text))
            Box(Modifier.width(24.dp).height(3.dp).clip(RoundedCornerShape(2.dp)).background(p.textMuted))
            Spacer(Modifier.weight(1f))
            Row(
                Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(3.dp))
                    .background(p.surface)
                    .border(0.75.dp, p.border, RoundedCornerShape(3.dp))
                    .padding(horizontal = 3.dp, vertical = 2.5.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Spacer(Modifier.weight(1f))
                Box(Modifier.size(5.dp).clip(CircleShape).background(p.accent))
            }
        }
    }
}

/** Split Light / Dark preview representing Android's system setting. */
@Composable
private fun SystemMiniPreview() {
    val colors = HalTheme.colors
    Row(
        Modifier
            .width(76.dp)
            .height(50.dp)
            .clip(RoundedCornerShape(6.dp))
            .border(1.dp, colors.borderStrong, RoundedCornerShape(6.dp)),
    ) {
        Column(
            Modifier.weight(1f).fillMaxHeight().background(LightPreview.appBg).padding(6.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Box(Modifier.width(22.dp).height(3.5.dp).clip(RoundedCornerShape(2.dp)).background(LightPreview.text))
            Box(Modifier.width(16.dp).height(3.dp).clip(RoundedCornerShape(2.dp)).background(LightPreview.textMuted))
            Spacer(Modifier.weight(1f))
            Box(Modifier.size(6.dp).clip(CircleShape).background(LightPreview.accent))
        }
        Box(Modifier.width(1.dp).fillMaxHeight().background(colors.borderStrong))
        Column(
            Modifier.weight(1f).fillMaxHeight().background(DarkPreview.appBg).padding(6.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Box(Modifier.width(22.dp).height(3.5.dp).clip(RoundedCornerShape(2.dp)).background(DarkPreview.text))
            Box(Modifier.width(16.dp).height(3.dp).clip(RoundedCornerShape(2.dp)).background(DarkPreview.textMuted))
            Spacer(Modifier.weight(1f))
            Box(Modifier.size(6.dp).clip(CircleShape).background(DarkPreview.accent))
        }
    }
}
