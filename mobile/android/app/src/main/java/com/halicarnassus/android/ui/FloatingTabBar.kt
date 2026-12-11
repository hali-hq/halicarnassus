package com.halicarnassus.android.ui

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.KeyboardArrowUp
import androidx.compose.material.icons.outlined.MoreHoriz
import androidx.compose.material.icons.outlined.Tune
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.R

/** The floating tab bar's height, its gap above the navigation bar, and the room a panel leaves for it. */
internal val FloatingBarHeight = 60.dp
internal val FloatingBarGap = 12.dp
internal val FloatingBarPanelRoom = 92.dp

/** Attention dot shown on a bottom tab's icon (e.g. Threads or Projects). */
internal enum class TabAttention { NONE, NEEDS_INPUT, ASKED, UNSEEN }

/** One tab in [FloatingTabBar], [MoreTabsSheet], or [CustomizeTabsSheet]. */
@Immutable
internal data class FloatingTabItem(
    val key: String,
    val label: String,
    val attention: TabAttention = TabAttention.NONE,
    val attentionDescription: String? = null,
    val icon: @Composable (tint: Color, size: Dp) -> Unit,
)

/**
 * A fade from clear to the canvas over the bottom edge (the navigation bar
 * and a little above it), behind floating controls, so content scrolling
 * under them doesn't end in a hard line at the screen's edge.
 */
@Composable
internal fun BottomFade(modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    val nav = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding()
    val fadeBrush = remember(colors.appBg) {
        Brush.verticalGradient(listOf(Color.Transparent, colors.appBg.copy(alpha = 0.78f)))
    }
    Box(
        modifier
            .fillMaxWidth()
            .height(nav + 40.dp)
            .background(fadeBrush),
    )
}

/**
 * The floating capsule tab bar shared across the Projects screen, Project Hub,
 * and Thread Panels: up to [TAB_BAR_SLOTS] tabs, `More` taking the last slot
 * when they don't all fit, the open one on a full-height pill. A long press
 * on any tab opens Customize tabs.
 */
@Composable
internal fun FloatingTabBar(
    tabs: List<FloatingTabItem>,
    hasMore: Boolean,
    selectedKey: String,
    moreSelected: Boolean,
    tabsLabel: String,
    onSelect: (String) -> Unit,
    onMore: () -> Unit,
    onCustomize: () -> Unit,
    horizontalPadding: Dp = 16.dp,
) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.pill
    Row(
        Modifier
            .padding(horizontal = horizontalPadding)
            .widthIn(max = 460.dp)
            .fillMaxWidth()
            .shadow(elevation = 10.dp, shape = shape)
            .clip(shape)
            .background(colors.menuBg)
            .border(1.dp, if (colors.isLight) colors.border else colors.borderStrong, shape)
            .height(FloatingBarHeight)
            .padding(4.dp)
            .semantics { contentDescription = tabsLabel },
    ) {
        for (tab in tabs) {
            TabSlot(
                label = tab.label,
                selected = tab.key == selectedKey,
                attention = tab.attention,
                attentionDescription = tab.attentionDescription,
                onClick = { onSelect(tab.key) },
                onLongClick = onCustomize,
                icon = { tint -> tab.icon(tint, 22.dp) },
            )
        }
        if (hasMore) {
            TabSlot(
                label = stringResource(R.string.hub_tab_more),
                selected = moreSelected,
                attention = TabAttention.NONE,
                attentionDescription = null,
                onClick = onMore,
                onLongClick = onCustomize,
                icon = { tint ->
                    Icon(Icons.Outlined.MoreHoriz, null, tint = tint, modifier = Modifier.size(22.dp))
                },
            )
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun RowScope.TabSlot(
    label: String,
    selected: Boolean,
    attention: TabAttention,
    attentionDescription: String?,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
    icon: @Composable (Color) -> Unit,
) {
    val colors = HalTheme.colors
    val light = colors.isLight
    val tint = when {
        !selected -> colors.textMuted
        light -> colors.text
        else -> colors.accent
    }
    Column(
        Modifier
            .weight(1f)
            .fillMaxHeight()
            .clip(HalTheme.shapes.pill)
            .background(if (selected) colors.accentSoft else Color.Transparent)
            .combinedClickable(
                role = Role.Tab,
                onClick = onClick,
                onLongClick = onLongClick,
                onLongClickLabel = stringResource(R.string.hub_customize_tabs),
            )
            .semantics {
                this.selected = selected
                if (attentionDescription != null) contentDescription = attentionDescription
            },
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Box {
            icon(tint)
            if (attention != TabAttention.NONE) {
                // A cutout ring in the slot's colour separates it from the icon.
                val behind = if (selected) colors.accentSoft.compositeOver(colors.menuBg) else colors.menuBg
                Box(
                    Modifier
                        .align(Alignment.TopEnd)
                        .offset(x = 5.5.dp, y = (-3.5).dp)
                        .size(11.dp)
                        .clip(HalTheme.shapes.pill)
                        .background(behind)
                        .padding(1.5.dp)
                        .clip(HalTheme.shapes.pill)
                        .background(
                            when (attention) {
                                TabAttention.NEEDS_INPUT -> colors.warning
                                TabAttention.ASKED -> colors.asked
                                else -> colors.success
                            },
                        ),
                )
            }
        }
        Text(
            label,
            style = MaterialTheme.typography.labelSmall,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
            color = tint,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(horizontal = 6.dp),
        )
    }
}

/** Overflow sheet for tabs beyond [TAB_BAR_SLOTS] - 1, with a link to Customize tabs. */
@Composable
internal fun MoreTabsSheet(
    title: String,
    tabs: List<FloatingTabItem>,
    selectedKey: String,
    onSelect: (String) -> Unit,
    onCustomize: () -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = HalTheme.colors
    HalSheet(
        onDismiss,
        pinned = {
            Text(
                title.uppercase(),
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.SemiBold,
                color = colors.textFaint,
                modifier = Modifier.padding(start = 4.dp, bottom = 4.dp),
            )
        },
        footer = {
            HorizontalDivider(color = colors.border)
            SheetRow(
                title = stringResource(R.string.hub_customize_tabs),
                selected = false,
                icon = { tint -> Icon(Icons.Outlined.Tune, null, tint = tint, modifier = Modifier.size(18.dp)) },
                onClick = onCustomize,
            )
        },
    ) {
        for (tab in tabs) {
            SheetRow(
                title = tab.label,
                selected = tab.key == selectedKey,
                icon = { tint -> tab.icon(tint, 18.dp) },
                onClick = { onSelect(tab.key) },
            )
        }
    }
}

/** Reorder a floating tab bar's tabs with Move up / Move down, or reset them to catalog order. */
@Composable
internal fun CustomizeTabsSheet(
    order: List<String>,
    defaultOrder: List<String>,
    itemsByKey: Map<String, FloatingTabItem>,
    onChange: (List<String>) -> Unit,
    onDismiss: () -> Unit,
    /** More options below the tabs (the Project Hub's Threads options). */
    extra: (@Composable ColumnScope.() -> Unit)? = null,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val overflows = order.size > TAB_BAR_SLOTS
    val inBar = if (overflows) TAB_BAR_SLOTS - 1 else order.size
    HalSheet(
        onDismiss,
        pinned = {
            Row(verticalAlignment = Alignment.CenterVertically) {
                SheetHeading(stringResource(R.string.hub_customize_tabs), Modifier.weight(1f))
                TextButton(
                    onClick = {
                        HalHaptics.click(view)
                        onChange(defaultOrder)
                    },
                    enabled = order != defaultOrder,
                ) {
                    Text(
                        stringResource(R.string.hub_reset_tabs),
                        color = if (order != defaultOrder) colors.accent else colors.textFaint,
                    )
                }
            }
            Text(
                stringResource(if (overflows) R.string.hub_customize_body_more else R.string.hub_customize_body),
                style = MaterialTheme.typography.bodyMedium,
                color = colors.textMuted,
            )
        },
    ) {
        order.forEachIndexed { index, key ->
            val item = itemsByKey[key] ?: return@forEachIndexed
            if (overflows && (index == 0 || index == inBar)) {
                Text(
                    stringResource(if (index == 0) R.string.hub_in_bar else R.string.hub_in_more).uppercase(),
                    style = MaterialTheme.typography.labelSmall,
                    fontWeight = FontWeight.SemiBold,
                    color = colors.textFaint,
                    modifier = Modifier.padding(start = 4.dp, top = if (index == 0) 4.dp else 10.dp),
                )
            }
            Row(
                Modifier
                    .fillMaxWidth()
                    .clip(HalTheme.shapes.control)
                    .background(colors.surfaceHover.copy(alpha = 0.5f))
                    .heightIn(min = 52.dp)
                    .padding(start = 10.dp, end = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Box(
                    Modifier.size(34.dp).clip(HalTheme.shapes.item).background(colors.surfaceHover),
                    contentAlignment = Alignment.Center,
                ) { item.icon(colors.textMuted, 18.dp) }
                Text(
                    item.label,
                    style = MaterialTheme.typography.bodyLarge,
                    color = colors.text,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                TabMoveButton(
                    up = true,
                    title = item.label,
                    enabled = index > 0,
                    onClick = { onChange(moveTab(order, index, -1)) },
                )
                TabMoveButton(
                    up = false,
                    title = item.label,
                    enabled = index < order.lastIndex,
                    onClick = { onChange(moveTab(order, index, 1)) },
                )
            }
        }
        extra?.invoke(this)
    }
}

@Composable
private fun TabMoveButton(up: Boolean, title: String, enabled: Boolean, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val view = LocalView.current
    IconButton(
        onClick = {
            HalHaptics.click(view)
            onClick()
        },
        enabled = enabled,
        modifier = Modifier.size(44.dp),
    ) {
        Icon(
            if (up) Icons.Outlined.KeyboardArrowUp else Icons.Outlined.KeyboardArrowDown,
            contentDescription = stringResource(if (up) R.string.hub_move_up else R.string.hub_move_down, title),
            tint = if (enabled) colors.textMuted else colors.textFaint.copy(alpha = 0.4f),
        )
    }
}
