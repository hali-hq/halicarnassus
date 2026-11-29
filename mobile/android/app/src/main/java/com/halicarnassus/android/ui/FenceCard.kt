package com.halicarnassus.android.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.os.Build
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.OpenInFull
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.R
import kotlinx.coroutines.delay

/** Default reserved body height while a claimed fence block mounts from the Mac. */
val FENCE_LOADING_HEIGHT: Dp = 180.dp

/**
 * Calm loading card shown while a closed claimed code block (`mermaid`,
 * `vega-lite`, …) mounts and waits for its first `UiTree` from the Mac.
 * Matches [CodeBlock]'s frame and keeps a working local Copy button so the
 * user is never blocked while the diagram renders.
 */
@Composable
fun FenceLoadingCard(
    language: String?,
    code: String,
    modifier: Modifier = Modifier,
    reservedHeight: Dp = FENCE_LOADING_HEIGHT,
) {
    val colors = HalTheme.colors
    val context = LocalContext.current
    val view = LocalView.current
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1500)
            copied = false
        }
    }
    val headerLabel = language?.takeIf { it.isNotBlank() } ?: stringResource(R.string.code_plain)
    Surface(
        color = colors.codeBg,
        contentColor = colors.text,
        shape = RoundedCornerShape(8.dp),
        border = BorderStroke(1.dp, colors.border),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column {
            Row(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp)
                    .padding(start = 12.dp, end = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    headerLabel,
                    style = MaterialTheme.typography.labelSmall,
                    color = colors.textFaint,
                    modifier = Modifier.weight(1f),
                )
                Row(
                    Modifier
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable {
                            HalHaptics.confirm(view)
                            val clip = context.getSystemService(ClipboardManager::class.java)
                            clip?.setPrimaryClip(ClipData.newPlainText(headerLabel, code))
                            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                                copied = true
                            }
                        }
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        if (copied) Icons.Outlined.Check else Icons.Outlined.ContentCopy,
                        contentDescription = null,
                        modifier = Modifier.size(16.dp),
                        tint = if (copied) colors.success else colors.textFaint,
                    )
                    Text(
                        stringResource(if (copied) R.string.action_copied else R.string.action_copy),
                        style = MaterialTheme.typography.labelSmall,
                        color = if (copied) colors.success else colors.textFaint,
                    )
                }
            }
            HorizontalDivider(color = colors.border)
            Box(
                Modifier
                    .fillMaxWidth()
                    .height(reservedHeight),
                contentAlignment = Alignment.Center,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    PulsingDot(color = colors.accent, size = 8.dp)
                    Text(
                        stringResource(R.string.diagram_loading),
                        style = MaterialTheme.typography.labelMedium,
                        color = colors.textFaint,
                    )
                }
            }
        }
    }
}

/**
 * Non-overlapping expand row placed below a fence card when a plugin renders an
 * inline vector scene without its own expand button in the header.
 */
@Composable
fun ExpandVectorFooter(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val label = stringResource(R.string.diagram_expand)
    Row(
        modifier = modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.End,
    ) {
        Row(
            Modifier
                .heightIn(min = 44.dp)
                .clip(RoundedCornerShape(6.dp))
                .clickable(role = Role.Button) {
                    HalHaptics.click(view)
                    onClick()
                }
                .padding(horizontal = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Icon(
                Icons.Outlined.OpenInFull,
                contentDescription = null,
                modifier = Modifier.size(14.dp),
                tint = colors.textFaint,
            )
            Text(
                label,
                style = MaterialTheme.typography.labelSmall,
                color = colors.textFaint,
            )
        }
    }
}
