package com.halicarnassus.android.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.os.Build
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.FitScreen
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.view.WindowCompat
import com.halicarnassus.android.R
import kotlinx.coroutines.delay

/**
 * Full-screen interactive viewer for a [SceneData] (Mermaid diagram, Vega-Lite
 * chart, or any plugin vector scene): native pinch-to-zoom (1×–8×), drag pan,
 * double-tap to zoom/reset, hotspot tooltips/actions, and crisp vector drawing
 * at every magnification. Modeled on [ImageViewer].
 */
@Composable
fun VectorViewer(
    scene: SceneData,
    title: String?,
    copySource: String?,
    onHotspotAction: ((String) -> Unit)? = null,
    onDismiss: () -> Unit,
) {
    val colors = HalTheme.colors
    val context = LocalContext.current
    val hostView = LocalView.current
    // Theme-matched opaque backdrop so light-mode diagrams stay legible.
    val backdrop = colors.codeBg.compositeOver(colors.appBg)
    val pillBg = colors.menuBg.copy(alpha = 0.92f)

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(
            usePlatformDefaultWidth = false,
            decorFitsSystemWindows = false,
        ),
    ) {
        val dialogView = LocalView.current
        SideEffect {
            val window = (dialogView.parent as? DialogWindowProvider)?.window ?: return@SideEffect
            val controller = WindowCompat.getInsetsController(window, dialogView)
            controller.isAppearanceLightStatusBars = colors.isLight
            controller.isAppearanceLightNavigationBars = colors.isLight
        }
        var vectorView by remember(scene.key) { mutableStateOf(VectorView()) }
        var chrome by remember { mutableStateOf(true) }
        var copied by remember { mutableStateOf(false) }

        LaunchedEffect(copied) {
            if (copied) {
                delay(1500)
                copied = false
            }
        }

        Box(Modifier.fillMaxSize().background(backdrop)) {
            VectorSceneCanvas(
                scene = scene,
                view = vectorView,
                panZoom = true,
                onViewChange = { vectorView = it },
                onHotspotAction = onHotspotAction,
                onTapBackground = { chrome = !chrome },
                modifier = Modifier
                    .fillMaxSize()
                    .safeDrawingPadding()
                    .padding(12.dp),
            )

            if (chrome) {
                Row(
                    Modifier
                        .fillMaxWidth()
                        .safeDrawingPadding()
                        .padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                        if (!title.isNullOrBlank()) {
                            Surface(
                                color = pillBg,
                                shape = RoundedCornerShape(50),
                                border = BorderStroke(1.dp, colors.borderStrong),
                            ) {
                                Text(
                                    text = title,
                                    style = MaterialTheme.typography.labelLarge,
                                    color = colors.text,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                                )
                            }
                        }
                    }

                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        if (!vectorView.isDefault) {
                            Surface(
                                color = pillBg,
                                shape = RoundedCornerShape(50),
                                border = BorderStroke(1.dp, colors.borderStrong),
                                modifier = Modifier
                                    .clip(RoundedCornerShape(50))
                                    .clickable {
                                        HalHaptics.click(hostView)
                                        vectorView = VectorView()
                                    },
                            ) {
                                Row(
                                    Modifier
                                        .heightIn(min = 40.dp)
                                        .padding(horizontal = 12.dp, vertical = 6.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                                ) {
                                    Icon(
                                        Icons.Outlined.FitScreen,
                                        contentDescription = null,
                                        modifier = Modifier.size(16.dp),
                                        tint = colors.textMuted,
                                    )
                                    Text(
                                        stringResource(R.string.diagram_fit),
                                        style = MaterialTheme.typography.labelMedium,
                                        color = colors.text,
                                    )
                                }
                            }
                        }

                        if (copySource != null) {
                            IconButton(
                                onClick = {
                                    HalHaptics.confirm(hostView)
                                    val clip = context.getSystemService(ClipboardManager::class.java)
                                    clip?.setPrimaryClip(
                                        ClipData.newPlainText(title ?: "diagram", copySource),
                                    )
                                    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                                        copied = true
                                    }
                                },
                                colors = IconButtonDefaults.iconButtonColors(
                                    containerColor = pillBg,
                                    contentColor = if (copied) colors.success else colors.text,
                                ),
                                shape = CircleShape,
                            ) {
                                Icon(
                                    if (copied) Icons.Outlined.Check else Icons.Outlined.ContentCopy,
                                    contentDescription = stringResource(
                                        if (copied) R.string.action_copied else R.string.action_copy,
                                    ),
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                        }

                        IconButton(
                            onClick = {
                                HalHaptics.click(hostView)
                                onDismiss()
                            },
                            colors = IconButtonDefaults.iconButtonColors(
                                containerColor = pillBg,
                                contentColor = colors.text,
                            ),
                            shape = CircleShape,
                        ) {
                            Icon(
                                Icons.Outlined.Close,
                                contentDescription = stringResource(R.string.action_close),
                                modifier = Modifier.size(20.dp),
                            )
                        }
                    }
                }
            }
        }
    }
}
