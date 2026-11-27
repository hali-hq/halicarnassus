package com.halicarnassus.android.ui

import android.content.Intent
import android.text.format.DateUtils
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.rememberTransformableState
import androidx.compose.foundation.gestures.transformable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.HelpOutline
import androidx.compose.material.icons.outlined.CloudOff
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import coil3.compose.AsyncImage
import com.halicarnassus.android.R
import com.halicarnassus.android.data.HalImage
import com.halicarnassus.android.data.Hub
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo

/** One line saying where the connection stands, for a top bar's subtitle. */
@Composable
fun connectionLine(state: ConnectionState): String = when (state) {
    is ConnectionState.Connected -> stringResource(R.string.status_connected)
    is ConnectionState.Connecting -> stringResource(R.string.status_connecting)
    is ConnectionState.Pairing -> stringResource(R.string.status_pairing)
    is ConnectionState.Waiting -> stringResource(R.string.status_waiting)
    ConnectionState.Paused -> stringResource(R.string.status_paused)
    is ConnectionState.Refused -> stringResource(R.string.status_refused)
    ConnectionState.NotPaired -> stringResource(R.string.status_not_paired)
}

/**
 * What's wrong with the connection, and what to do about it, under the top
 * bar. Nothing while connected.
 */
@Composable
fun ConnectionBanner(hub: Hub, modifier: Modifier = Modifier) {
    val state by hub.connection.collectAsStateWithLifecycle()
    val tailscaleOn by hub.tailscaleOn.collectAsStateWithLifecycle()
    val pairing by hub.pairing.collectAsStateWithLifecycle()
    val context = LocalContext.current
    var confirmUnpair by remember { mutableStateOf(false) }
    if (confirmUnpair) {
        AlertDialog(
            onDismissRequest = { confirmUnpair = false },
            title = { Text(stringResource(R.string.unpair_title)) },
            text = { Text(stringResource(R.string.unpair_body, pairing?.hostName ?: "")) },
            confirmButton = {
                TextButton(onClick = {
                    confirmUnpair = false
                    hub.unpair()
                }) { Text(stringResource(R.string.action_unpair)) }
            },
            dismissButton = {
                TextButton(onClick = { confirmUnpair = false }) { Text(stringResource(R.string.action_cancel)) }
            },
        )
    }
    val problemNote by hub.problem.collectAsStateWithLifecycle()
    problemNote?.let { note ->
        Surface(color = MaterialTheme.colorScheme.tertiaryContainer, modifier = modifier.fillMaxWidth()) {
            Text(
                note,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onTertiaryContainer,
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
            )
        }
    }
    val connecting = state is ConnectionState.Connecting && (state as ConnectionState.Connecting).attempt == 0u
    AnimatedVisibility(connecting, enter = expandVertically(), exit = shrinkVertically()) {
        LinearProgressIndicator(Modifier.fillMaxWidth())
    }
    val problem = when (val s = state) {
        is ConnectionState.Waiting -> s.error
        is ConnectionState.Connecting -> if (s.attempt > 0u) stringResource(R.string.status_connecting) else null
        is ConnectionState.Refused -> s.message
        else -> null
    }
    AnimatedVisibility(problem != null, enter = expandVertically(), exit = shrinkVertically()) {
        Surface(color = MaterialTheme.colorScheme.errorContainer, modifier = modifier.fillMaxWidth()) {
            Row(
                Modifier.padding(start = 16.dp, end = 8.dp, top = 8.dp, bottom = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    Icons.Outlined.CloudOff,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.onErrorContainer,
                )
                Column(Modifier.weight(1f).padding(horizontal = 12.dp)) {
                    Text(
                        stringResource(R.string.banner_cant_reach, pairing?.hostName ?: ""),
                        style = MaterialTheme.typography.titleSmall,
                        color = MaterialTheme.colorScheme.onErrorContainer,
                    )
                    Text(
                        problem.orEmpty(),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onErrorContainer,
                    )
                }
                val tailscale = remember {
                    context.packageManager.getLaunchIntentForPackage(TAILSCALE_PACKAGE)
                }
                val unknownDevice = (state as? ConnectionState.Waiting)?.unknownDevice == true
                when {
                    // Only on the user's word: a refusal is unauthenticated.
                    state is ConnectionState.Refused || unknownDevice -> TextButton(onClick = { confirmUnpair = true }) {
                        Text(stringResource(R.string.action_pair_again))
                    }
                    !tailscaleOn && tailscale != null -> TextButton(onClick = {
                        context.startActivity(tailscale.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                    }) { Text(stringResource(R.string.action_open_tailscale)) }
                    else -> TextButton(onClick = { hub.retry() }) { Text(stringResource(R.string.action_retry)) }
                }
            }
        }
    }
}

private const val TAILSCALE_PACKAGE = "com.tailscale.ipn"

/** A thread's state at a glance: needs input, running, unseen, or nothing. */
@Composable
fun ThreadStatusIcon(thread: ThreadInfo, modifier: Modifier = Modifier) {
    Box(modifier.size(24.dp), contentAlignment = Alignment.Center) {
        when {
            thread.needsInput -> Icon(
                Icons.AutoMirrored.Outlined.HelpOutline,
                contentDescription = stringResource(R.string.cd_needs_input),
                tint = MaterialTheme.colorScheme.error,
            )
            thread.running -> CircularProgressIndicator(
                modifier = Modifier.size(18.dp),
                strokeWidth = 2.dp,
            )
            thread.unseen -> Box(
                Modifier.size(10.dp).clip(CircleShape).background(MaterialTheme.colorScheme.primary),
            )
        }
    }
}

/** A project's icon from the Mac, or its initial. */
@Composable
fun ProjectAvatar(project: ProjectInfo, size: Dp = 40.dp) {
    val shape = RoundedCornerShape(size / 4)
    val icon = project.icon
    if (icon != null) {
        AsyncImage(
            model = HalImage(icon),
            contentDescription = null,
            contentScale = ContentScale.Crop,
            modifier = Modifier.size(size).clip(shape),
        )
    } else {
        Box(
            Modifier.size(size).clip(shape).background(MaterialTheme.colorScheme.secondaryContainer),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                project.name.take(1).uppercase(),
                style = MaterialTheme.typography.titleMedium,
                color = MaterialTheme.colorScheme.onSecondaryContainer,
            )
        }
    }
}

/** "5 min. ago" for Unix seconds. */
fun relativeTime(seconds: Long): String = DateUtils.getRelativeTimeSpanString(
    seconds * 1000,
    System.currentTimeMillis(),
    DateUtils.MINUTE_IN_MILLIS,
    DateUtils.FORMAT_ABBREV_RELATIVE,
).toString()

/** An image from the Mac, tappable to view full screen. */
@Composable
fun HalThumbnail(ref: String, size: Dp, modifier: Modifier = Modifier) {
    var viewing by remember { mutableStateOf(false) }
    AsyncImage(
        model = HalImage(ref),
        contentDescription = stringResource(R.string.cd_image),
        contentScale = ContentScale.Crop,
        modifier = modifier
            .size(size)
            .clip(RoundedCornerShape(12.dp))
            .background(MaterialTheme.colorScheme.surfaceContainerHighest)
            .clickable { viewing = true },
    )
    if (viewing) ImageViewer(ref) { viewing = false }
}

/** An image full screen, pinch to zoom, tap to close. */
@Composable
fun ImageViewer(ref: String, onDismiss: () -> Unit) {
    Dialog(onDismissRequest = onDismiss, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        var scale by remember { mutableFloatStateOf(1f) }
        var offset by remember { mutableStateOf(Offset.Zero) }
        val transform = rememberTransformableState { _, zoom, pan, _ ->
            scale = (scale * zoom).coerceIn(1f, 6f)
            offset = if (scale == 1f) Offset.Zero else offset + pan
        }
        Box(
            Modifier.fillMaxSize().background(Color.Black).clickable(onClick = onDismiss),
            contentAlignment = Alignment.Center,
        ) {
            AsyncImage(
                model = HalImage(ref),
                contentDescription = stringResource(R.string.cd_image),
                contentScale = ContentScale.Fit,
                modifier = Modifier
                    .fillMaxSize()
                    .transformable(transform)
                    .graphicsLayer {
                        scaleX = scale
                        scaleY = scale
                        translationX = offset.x
                        translationY = offset.y
                    },
            )
        }
    }
}

/** A centered message for an empty or failed screen. */
@Composable
fun EmptyState(title: String, modifier: Modifier = Modifier, body: String? = null) {
    Column(
        modifier.fillMaxSize().padding(32.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            title,
            style = MaterialTheme.typography.titleMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (body != null) {
            Text(
                body,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 4,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

/**
 * A message or new thread waiting to go to the Mac, with a way to take it
 * back. Held in memory only, so it says it's kept while the app is open.
 */
@Composable
fun PendingRow(text: String, onCancel: () -> Unit, modifier: Modifier = Modifier) {
    Row(modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Icon(
            Icons.Outlined.Schedule,
            null,
            Modifier.size(16.dp),
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Column(Modifier.weight(1f).padding(horizontal = 8.dp)) {
            Text(
                text,
                style = MaterialTheme.typography.bodyMedium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                stringResource(R.string.pending_waiting),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        TextButton(onClick = onCancel) { Text(stringResource(R.string.action_cancel)) }
    }
}
