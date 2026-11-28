package com.halicarnassus.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.outlined.LaptopMac
import androidx.compose.material.icons.outlined.LinkOff
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Hub
import com.halicarnassus.android.data.PairedMac
import com.halicarnassus.core.ConnectionState

/** Dedicated Settings screen: every paired Mac with its connection and Unpair, theme, and app icon. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(
    hub: Hub,
    themeChoice: HalThemeChoice,
    onChooseTheme: (HalThemeChoice) -> Unit,
    fontScale: HalFontScale,
    onChooseFontScale: (HalFontScale) -> Unit,
    appIcon: HalAppIcon,
    onChooseAppIcon: (HalAppIcon) -> Unit,
    onBack: () -> Unit,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    val machines by hub.machines.collectAsStateWithLifecycle()
    // The Mac whose Unpair was tapped (its id), until confirmed or cancelled.
    var confirmUnpair by rememberSaveable { mutableStateOf<String?>(null) }
    val scroll = TopAppBarDefaults.pinnedScrollBehavior()

    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            modifier = Modifier.nestedScroll(scroll.nestedScrollConnection),
            containerColor = Color.Transparent,
            contentColor = colors.text,
            topBar = {
                Column {
                    TopAppBar(
                        colors = halTopAppBarColors(),
                        title = {
                            Text(
                                stringResource(R.string.settings_title),
                                style = MaterialTheme.typography.titleLarge,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        },
                        navigationIcon = {
                            IconButton(onClick = onBack) {
                                Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.action_back))
                            }
                        },
                        scrollBehavior = scroll,
                    )
                    HorizontalDivider(color = colors.border)
                }
            },
        ) { padding ->
            Column(
                Modifier
                    .fillMaxSize()
                    .padding(padding)
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 14.dp)
                    .navigationBarsPadding(),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (machines.isNotEmpty()) {
                    Text(
                        stringResource(if (machines.size > 1) R.string.settings_macs_heading else R.string.settings_mac_heading),
                        style = MaterialTheme.typography.labelMedium,
                        color = colors.textFaint,
                    )
                }
                machines.forEach { machine ->
                    key(machine.hostId) {
                        val mac by machine.pairing.collectAsStateWithLifecycle()
                        val connection by machine.connection.collectAsStateWithLifecycle()
                        mac?.let {
                            PairedMacCard(
                                mac = it,
                                connection = connection,
                                onUnpair = {
                                    HalHaptics.click(view)
                                    confirmUnpair = machine.hostId
                                },
                            )
                        }
                    }
                }
                AppearanceContent(
                    choice = themeChoice,
                    onSelect = onChooseTheme,
                    fontScale = fontScale,
                    onSelectFontScale = onChooseFontScale,
                    appIcon = appIcon,
                    onSelectAppIcon = onChooseAppIcon,
                    modifier = Modifier.padding(top = if (machines.isNotEmpty()) 6.dp else 0.dp),
                )
            }
        }
    }

    val unpairing = confirmUnpair?.let(hub::machine)
    if (unpairing != null) {
        val name = unpairing.pairing.collectAsStateWithLifecycle().value?.hostName.orEmpty()
        AlertDialog(
            onDismissRequest = { confirmUnpair = null },
            containerColor = colors.menuBg,
            titleContentColor = colors.text,
            textContentColor = colors.textMuted,
            shape = RoundedCornerShape(12.dp),
            title = { Text(stringResource(R.string.unpair_title)) },
            text = { Text(stringResource(R.string.unpair_body, name)) },
            confirmButton = {
                TextButton(onClick = {
                    HalHaptics.reject(view)
                    confirmUnpair = null
                    unpairing.unpair()
                }) { Text(stringResource(R.string.action_unpair), color = colors.danger) }
            },
            dismissButton = {
                TextButton(onClick = { confirmUnpair = null }) {
                    Text(stringResource(R.string.action_cancel), color = colors.textMuted)
                }
            },
        )
    }
}

@Composable
private fun PairedMacCard(
    mac: PairedMac,
    connection: ConnectionState,
    onUnpair: () -> Unit,
) {
    val colors = HalTheme.colors
    val connected = connection is ConnectionState.Connected
    Surface(
        color = colors.surfaceOpaque,
        shape = RoundedCornerShape(10.dp),
        border = BorderStroke(1.dp, colors.border),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.fillMaxWidth()) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 14.dp, vertical = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Box(
                    Modifier
                        .size(36.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .background(colors.surfaceHover),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        Icons.Outlined.LaptopMac,
                        contentDescription = null,
                        modifier = Modifier.size(20.dp),
                        tint = colors.textMuted,
                    )
                }
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(
                        mac.hostName,
                        style = MaterialTheme.typography.titleSmall,
                        color = colors.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Box(
                            Modifier
                                .size(7.dp)
                                .clip(CircleShape)
                                .background(connectionColor(connection)),
                        )
                        Text(
                            connectionLine(connection),
                            style = MaterialTheme.typography.bodySmall,
                            color = if (connected) colors.textMuted else colors.warning,
                        )
                    }
                }
            }
            if (mac.lan != null || mac.tailnet != null) {
                HorizontalDivider(color = colors.border.copy(alpha = colors.border.alpha * 0.6f))
                Column(
                    Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 14.dp, vertical = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    mac.lan?.let { lan ->
                        PathRow(stringResource(R.string.settings_path_lan), lan)
                    }
                    mac.tailnet?.let { ts ->
                        PathRow(stringResource(R.string.settings_path_tailscale), ts)
                    }
                }
            }
            HorizontalDivider(color = colors.border.copy(alpha = colors.border.alpha * 0.6f))
            Row(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .clickable(role = Role.Button, onClick = onUnpair)
                    .padding(horizontal = 14.dp, vertical = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Icon(
                    Icons.Outlined.LinkOff,
                    contentDescription = null,
                    modifier = Modifier.size(18.dp),
                    tint = colors.danger,
                )
                Text(
                    stringResource(R.string.settings_unpair_row),
                    style = MaterialTheme.typography.labelLarge,
                    color = colors.danger,
                )
            }
        }
    }
}

@Composable
private fun PathRow(label: String, value: String) {
    val colors = HalTheme.colors
    Row(
        Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text(
            label,
            style = MaterialTheme.typography.bodySmall,
            color = colors.textMuted,
        )
        Text(
            value,
            style = MaterialTheme.typography.bodySmall.copy(fontFamily = CodeFont),
            color = colors.textFaint,
            textAlign = TextAlign.End,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
    }
}
