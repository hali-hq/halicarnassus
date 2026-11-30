package com.halicarnassus.android.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.PanelInfo
import com.halicarnassus.core.PanelScope
import kotlin.math.roundToInt

/** Live catalog title for an open app-wide panel, falling back to the saved snapshot. */
internal fun resolveAppPanelTitle(
    appPanels: List<PanelInfo>,
    show: String,
    fallback: String,
): String = appPanels.firstOrNull { it.show == show }?.title?.takeIf { it.isNotBlank() }
    ?: fallback.takeIf { it.isNotBlank() }
    ?: show

/**
 * Full-screen host for an app-wide plugin panel (e.g. Token usage, Schedules)
 * opened from the drawer's Panels section. Occupies the conversation slot of
 * [SlidingPane] so swipe-right and Back open the drawer, rotation and Fold
 * unfold/fold keep the view mounted and resize smoothly, and there is no
 * right-hand project Panels pane.
 *
 * Also hosts the panel a tapped web link opens in (a pull request, say): mounted
 * with [props] (`{"link": …}`) and, for a project panel, [project]; [onClose]
 * puts a Back arrow where the drawer's menu button is.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AppPanelScreen(
    machine: Machine,
    show: String,
    fallbackTitle: String,
    showMacName: Boolean,
    onOpenDrawer: () -> Unit,
    showNotices: Boolean = true,
    props: String = "{}",
    project: String? = null,
    onClose: (() -> Unit)? = null,
) {
    val scope = if (project != null) PanelScope.PROJECT else PanelScope.APP
    val colors = HalTheme.colors
    val density = LocalDensity.current
    val view = LocalView.current
    val vm = viewModel(key = "app-panel:${machine.hostId}:${machine.instanceId}:$show:${project.orEmpty()}:$props") {
        PanelsViewModel(machine, project = project)
    }
    val host = vm.host
    val connection by machine.connection.collectAsStateWithLifecycle()
    val appPanels by machine.appPanels.collectAsStateWithLifecycle()
    val pairing by machine.pairing.collectAsStateWithLifecycle()
    val title = remember(appPanels, show, fallbackTitle) {
        resolveAppPanelTitle(appPanels, show, fallbackTitle)
    }
    val macSubtitle = if (showMacName) pairing?.hostName else null
    val panelHandle = host.liveHandle(panelMountKey(show, scope, null))
    val commandsFlow = remember(machine, panelHandle) { panelHandle?.let { machine.commandsFor(it) } }
    val commands = commandsFlow?.collectAsStateWithLifecycle()?.value.orEmpty()
    var showCommands by rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(panelHandle) { showCommands = false }
    LaunchedEffect(commands.isEmpty()) {
        if (commands.isEmpty()) showCommands = false
    }
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(machine, showNotices) {
        if (showNotices) machine.notices.collect { snackbar.showSnackbar(it) }
    }

    var widthDp by remember { mutableFloatStateOf(0f) }
    var heightDp by remember { mutableFloatStateOf(0f) }

    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            containerColor = Color.Transparent,
            contentColor = colors.text,
            topBar = {
                Column {
                    TopAppBar(
                        colors = halTopAppBarColors(),
                        title = {
                            Column {
                                Text(
                                    title,
                                    style = MaterialTheme.typography.titleLarge,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                if (!macSubtitle.isNullOrBlank()) {
                                    Text(
                                        macSubtitle,
                                        style = MaterialTheme.typography.labelMedium,
                                        color = colors.textFaint,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                        },
                        navigationIcon = {
                            if (onClose != null) {
                                IconButton(onClick = onClose) {
                                    Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.action_back))
                                }
                            } else {
                                IconButton(onClick = onOpenDrawer) {
                                    Icon(Icons.Filled.Menu, stringResource(R.string.action_open_navigation))
                                }
                            }
                        },
                        actions = {
                            if (commands.isNotEmpty()) {
                                IconButton(onClick = {
                                    HalHaptics.click(view)
                                    showCommands = true
                                }) {
                                    Icon(
                                        Icons.Outlined.MoreVert,
                                        contentDescription = stringResource(R.string.action_panel_commands),
                                        tint = colors.textMuted,
                                    )
                                }
                            }
                        },
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
            snackbarHost = { SnackbarHost(snackbar, Modifier.navigationBarsPadding()) },
            contentWindowInsets = WindowInsets(0),
        ) { padding ->
            Box(
                Modifier
                    .fillMaxSize()
                    .padding(padding)
                    .onSizeChanged { sz ->
                        if (sz.width > 0 && sz.height > 0) {
                            val w = (sz.width / density.density).roundToInt().toFloat()
                            val h = (sz.height / density.density).roundToInt().toFloat()
                            if (w != widthDp) widthDp = w
                            if (h != heightDp) heightDp = h
                        }
                    }
                    .windowInsetsPadding(WindowInsets.navigationBars.union(WindowInsets.ime)),
            ) {
                CompositionLocalProvider(LocalPanelVisible provides showNotices) {
                    MountedPanelView(
                        show = show,
                        scope = scope,
                        threadId = null,
                        title = title,
                        widthDp = widthDp,
                        heightDp = heightDp,
                        machine = machine,
                        host = host,
                        connection = connection,
                        handleBack = showNotices,
                        props = props,
                    )
                }
            }
        }
    }

    if (showCommands && panelHandle != null && commands.isNotEmpty()) {
        PanelCommandsSheet(
            title = title,
            commands = commands,
            onRun = { cmd -> machine.runViewCommand(panelHandle, cmd.name) },
            onDismiss = { showCommands = false },
        )
    }

    host.expanded?.let { current ->
        VectorViewer(
            scene = current.scene,
            title = current.title,
            copySource = current.copySource,
            onHotspotAction = current.onHotspotAction,
            onDismiss = host::closeVector,
        )
    }
}
