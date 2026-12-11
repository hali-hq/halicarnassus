package com.halicarnassus.android.ui

import android.Manifest
import android.content.Intent
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.selection.toggleable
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
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.outlined.LaptopMac
import androidx.compose.material.icons.outlined.LinkOff
import androidx.compose.material.icons.outlined.Notifications
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Hub
import com.halicarnassus.android.data.PairedMac
import com.halicarnassus.android.notifications.HalNotifications
import com.halicarnassus.android.notifications.NotificationSettings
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
                NotificationsSection(
                    hub = hub,
                    modifier = Modifier.padding(top = if (machines.isNotEmpty()) 6.dp else 0.dp),
                )
                AppearanceContent(
                    choice = themeChoice,
                    onSelect = onChooseTheme,
                    fontScale = fontScale,
                    onSelectFontScale = onChooseFontScale,
                    appIcon = appIcon,
                    onSelectAppIcon = onChooseAppIcon,
                    modifier = Modifier.padding(top = 6.dp),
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
            shape = HalTheme.shapes.menu,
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
        shape = HalTheme.shapes.card,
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
                        .clip(HalTheme.shapes.item)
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
                                .clip(HalTheme.shapes.pill)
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

@Composable
private fun NotificationsSection(
    hub: Hub,
    modifier: Modifier = Modifier,
) {
    val colors = HalTheme.colors
    val context = LocalContext.current
    val view = LocalView.current
    val prefs = hub.notificationPrefs
    val settings by prefs.settings.collectAsStateWithLifecycle()
    var hasPermission by remember { mutableStateOf(HalNotifications.hasPermission(context)) }
    var permissionDenied by rememberSaveable { mutableStateOf(false) }

    LifecycleEventEffect(Lifecycle.Event.ON_RESUME) {
        hasPermission = HalNotifications.hasPermission(context)
        if (hasPermission) permissionDenied = false
    }

    val permissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        hasPermission = granted && HalNotifications.hasPermission(context)
        if (hasPermission) {
            permissionDenied = false
            prefs.setEnabled(true)
            hub.syncNotifications()
        } else {
            permissionDenied = true
            prefs.setEnabled(false)
        }
    }

    val openSystemSettings: () -> Unit = {
        val intent = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).apply {
            putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
        }
        val _ = runCatching { context.startActivity(intent) }
    }

    val onToggleMaster: (Boolean) -> Unit = { want ->
        HalHaptics.click(view)
        if (!want) {
            permissionDenied = false
            prefs.setEnabled(false)
            hub.syncNotifications()
        } else if (HalNotifications.hasPermission(context)) {
            hasPermission = true
            permissionDenied = false
            prefs.setEnabled(true)
            hub.syncNotifications()
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            permissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        } else {
            permissionDenied = true
            openSystemSettings()
        }
    }

    Column(
        modifier = modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text(
            stringResource(R.string.settings_notifications_heading),
            style = MaterialTheme.typography.labelMedium,
            color = colors.textFaint,
        )
        Surface(
            color = colors.surfaceOpaque,
            shape = HalTheme.shapes.card,
            border = BorderStroke(1.dp, colors.border),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(Modifier.fillMaxWidth()) {
                NotificationToggleRow(
                    title = stringResource(R.string.settings_notifications_title),
                    subtitle = stringResource(R.string.settings_notifications_desc),
                    checked = settings.enabled && hasPermission,
                    onCheckedChange = onToggleMaster,
                    leadingIcon = {
                        Box(
                            Modifier
                                .size(36.dp)
                                .clip(HalTheme.shapes.item)
                                .background(colors.surfaceHover),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                Icons.Outlined.Notifications,
                                contentDescription = null,
                                modifier = Modifier.size(20.dp),
                                tint = colors.textMuted,
                            )
                        }
                    },
                )
                if (permissionDenied || (settings.enabled && !hasPermission)) {
                    HorizontalDivider(color = colors.border.copy(alpha = colors.border.alpha * 0.6f))
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 14.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Text(
                            stringResource(R.string.settings_notifications_permission_needed),
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.warning,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(onClick = openSystemSettings) {
                            Text(
                                stringResource(R.string.settings_notifications_open_settings),
                                color = colors.accent,
                            )
                        }
                    }
                }
                if (settings.enabled && hasPermission) {
                    NotificationKindToggles(
                        settings = settings,
                        onNeedsInput = {
                            HalHaptics.click(view)
                            prefs.setNeedsInput(it)
                        },
                        onFailed = {
                            HalHaptics.click(view)
                            prefs.setFailed(it)
                        },
                        onFinished = {
                            HalHaptics.click(view)
                            prefs.setFinished(it)
                        },
                        onAsked = {
                            HalHaptics.click(view)
                            prefs.setAsked(it)
                        },
                        onOpenSystemSettings = {
                            HalHaptics.click(view)
                            openSystemSettings()
                        },
                    )
                }
            }
        }
    }
}

@Composable
private fun NotificationKindToggles(
    settings: NotificationSettings,
    onNeedsInput: (Boolean) -> Unit,
    onFailed: (Boolean) -> Unit,
    onFinished: (Boolean) -> Unit,
    onAsked: (Boolean) -> Unit,
    onOpenSystemSettings: () -> Unit,
) {
    val colors = HalTheme.colors
    val dividerColor = colors.border.copy(alpha = colors.border.alpha * 0.6f)
    HorizontalDivider(color = dividerColor)
    NotificationToggleRow(
        title = stringResource(R.string.settings_notifications_needs_input),
        subtitle = stringResource(R.string.settings_notifications_needs_input_desc),
        checked = settings.needsInput,
        onCheckedChange = onNeedsInput,
    )
    HorizontalDivider(color = dividerColor)
    NotificationToggleRow(
        title = stringResource(R.string.settings_notifications_asked),
        subtitle = stringResource(R.string.settings_notifications_asked_desc),
        checked = settings.asked,
        onCheckedChange = onAsked,
    )
    HorizontalDivider(color = dividerColor)
    NotificationToggleRow(
        title = stringResource(R.string.settings_notifications_failed),
        subtitle = stringResource(R.string.settings_notifications_failed_desc),
        checked = settings.failed,
        onCheckedChange = onFailed,
    )
    HorizontalDivider(color = dividerColor)
    NotificationToggleRow(
        title = stringResource(R.string.settings_notifications_finished),
        subtitle = stringResource(R.string.settings_notifications_finished_desc),
        checked = settings.finished,
        onCheckedChange = onFinished,
    )
    HorizontalDivider(color = dividerColor)
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .clickable(role = Role.Button, onClick = onOpenSystemSettings)
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text(
            stringResource(R.string.settings_notifications_system),
            style = MaterialTheme.typography.bodyMedium,
            color = colors.textMuted,
            modifier = Modifier.weight(1f),
        )
        Icon(
            Icons.AutoMirrored.Filled.KeyboardArrowRight,
            contentDescription = null,
            modifier = Modifier.size(18.dp),
            tint = colors.textFaint,
        )
    }
}

@Composable
private fun NotificationToggleRow(
    title: String,
    subtitle: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    leadingIcon: (@Composable () -> Unit)? = null,
) {
    val colors = HalTheme.colors
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 56.dp)
            .toggleable(value = checked, role = Role.Switch, onValueChange = onCheckedChange)
            .padding(horizontal = 14.dp, vertical = 11.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (leadingIcon != null) leadingIcon()
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                title,
                style = MaterialTheme.typography.titleSmall,
                color = colors.text,
            )
            Text(
                subtitle,
                style = MaterialTheme.typography.bodySmall,
                color = colors.textMuted,
            )
        }
        Switch(
            checked = checked,
            onCheckedChange = null,
            colors = SwitchDefaults.colors(
                checkedThumbColor = colors.appBg,
                checkedTrackColor = colors.accent,
                uncheckedThumbColor = colors.textFaint,
                uncheckedTrackColor = colors.surfaceHover,
                uncheckedBorderColor = colors.border,
            ),
        )
    }
}
