package com.halicarnassus.android.ui

import android.content.Intent
import android.database.ContentObserver
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.format.DateUtils
import android.view.HapticFeedbackConstants
import android.view.View
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.rememberTransformableState
import androidx.compose.foundation.gestures.transformable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.CloudOff
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBarColors
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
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
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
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

/** Subtle system haptics (automatically respects Android's touch-feedback setting). */
object HalHaptics {
    fun click(view: View) {
        view.performHapticFeedback(HapticFeedbackConstants.CONTEXT_CLICK)
    }

    fun confirm(view: View) {
        val code = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            HapticFeedbackConstants.CONFIRM
        } else {
            HapticFeedbackConstants.CONTEXT_CLICK
        }
        view.performHapticFeedback(code)
    }

    fun reject(view: View) {
        val code = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            HapticFeedbackConstants.REJECT
        } else {
            HapticFeedbackConstants.LONG_PRESS
        }
        view.performHapticFeedback(code)
    }

    fun toggle(view: View, on: Boolean) {
        val code = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            if (on) HapticFeedbackConstants.TOGGLE_ON else HapticFeedbackConstants.TOGGLE_OFF
        } else {
            HapticFeedbackConstants.CLOCK_TICK
        }
        view.performHapticFeedback(code)
    }
}

/** Standard top app bar colors matching Hali's chrome surface. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun halTopAppBarColors(): TopAppBarColors {
    val colors = HalTheme.colors
    return TopAppBarDefaults.topAppBarColors(
        containerColor = colors.sidebarBg,
        scrolledContainerColor = colors.sidebarBg,
        titleContentColor = colors.text,
        navigationIconContentColor = colors.textMuted,
        actionIconContentColor = colors.textMuted,
    )
}

/**
 * Hali's signature calm pulsing activity dot (`ui::spinner()` on desktop:
 * 8px accent dot, alpha 0.25 ↔ 1.0 over 1000ms). Reads the animated alpha
 * in the draw phase (`graphicsLayer`) so running dots don't recompose each
 * frame, and follows live changes to Android's animator duration scale.
 */
@Composable
fun PulsingDot(
    modifier: Modifier = Modifier,
    color: Color = HalTheme.colors.accent,
    size: Dp = 8.dp,
    contentDescription: String? = null,
) {
    val context = LocalContext.current
    var animationsOn by remember(context) {
        mutableStateOf(animatorScaleEnabled(context))
    }
    DisposableEffect(context) {
        val uri = Settings.Global.getUriFor(Settings.Global.ANIMATOR_DURATION_SCALE)
        val observer = object : ContentObserver(Handler(Looper.getMainLooper())) {
            override fun onChange(selfChange: Boolean) {
                animationsOn = animatorScaleEnabled(context)
            }
        }
        context.contentResolver.registerContentObserver(uri, false, observer)
        onDispose { context.contentResolver.unregisterContentObserver(observer) }
    }
    val semantic = if (contentDescription != null) {
        Modifier.semantics { this.contentDescription = contentDescription }
    } else {
        Modifier
    }
    val alphaModifier = if (animationsOn) {
        val transition = rememberInfiniteTransition(label = "hal_pulse")
        val anim = transition.animateFloat(
            initialValue = 0.25f,
            targetValue = 1f,
            animationSpec = infiniteRepeatable(
                animation = tween(durationMillis = 1000, easing = FastOutSlowInEasing),
                repeatMode = RepeatMode.Reverse,
            ),
            label = "hal_pulse_alpha",
        )
        Modifier.graphicsLayer { alpha = anim.value }
    } else {
        Modifier.graphicsLayer { alpha = 0.85f }
    }
    Box(
        modifier
            .then(semantic)
            .size(size)
            .then(alphaModifier)
            .clip(CircleShape)
            .background(color),
    )
}

private fun animatorScaleEnabled(context: android.content.Context): Boolean =
    Settings.Global.getFloat(
        context.contentResolver,
        Settings.Global.ANIMATOR_DURATION_SCALE,
        1f,
    ) > 0f

/** Compact 4dp status/metadata pill matching desktop `pill()` / `ui::badge()`. */
@Composable
fun HalPill(
    text: String,
    fg: Color,
    bg: Color,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier
            .clip(RoundedCornerShape(4.dp))
            .background(bg)
            .padding(horizontal = 6.dp, vertical = 2.dp),
    ) {
        Text(
            text = text,
            style = MaterialTheme.typography.labelSmall,
            color = fg,
            maxLines = 1,
        )
    }
}

/** One line saying where the connection stands, for a top bar's subtitle. */
@Composable
fun connectionLine(state: ConnectionState): String = when (state) {
    is ConnectionState.Connected -> stringResource(R.string.status_connected)
    is ConnectionState.Connecting -> stringResource(R.string.status_connecting)
    is ConnectionState.Pairing -> stringResource(R.string.status_pairing)
    is ConnectionState.Waiting -> stringResource(R.string.status_waiting)
    ConnectionState.Paused -> stringResource(R.string.status_paused)
    is ConnectionState.Refused -> stringResource(R.string.status_refused)
    is ConnectionState.Unreachable -> stringResource(R.string.status_unreachable)
    ConnectionState.NotPaired -> stringResource(R.string.status_not_paired)
}

/**
 * What's wrong with the connection, and what to do about it, under the top
 * bar. Nothing while connected.
 */
@Composable
fun ConnectionBanner(hub: Hub, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    val state by hub.connection.collectAsStateWithLifecycle()
    val tailscaleOn by hub.tailscaleOn.collectAsStateWithLifecycle()
    val pairing by hub.pairing.collectAsStateWithLifecycle()
    val context = LocalContext.current
    var confirmUnpair by remember { mutableStateOf(false) }
    if (confirmUnpair) {
        AlertDialog(
            onDismissRequest = { confirmUnpair = false },
            containerColor = colors.menuBg,
            titleContentColor = colors.text,
            textContentColor = colors.textMuted,
            shape = RoundedCornerShape(12.dp),
            title = { Text(stringResource(R.string.unpair_title)) },
            text = { Text(stringResource(R.string.unpair_body, pairing?.hostName ?: "")) },
            confirmButton = {
                TextButton(onClick = {
                    confirmUnpair = false
                    hub.unpair()
                }) { Text(stringResource(R.string.action_unpair), color = colors.danger) }
            },
            dismissButton = {
                TextButton(onClick = { confirmUnpair = false }) {
                    Text(stringResource(R.string.action_cancel), color = colors.textMuted)
                }
            },
        )
    }
    val problemNote by hub.problem.collectAsStateWithLifecycle()
    problemNote?.let { note ->
        Column(modifier.fillMaxWidth().background(colors.surfaceOpaque)) {
            Text(
                note,
                style = MaterialTheme.typography.bodySmall,
                color = colors.textMuted,
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
            )
            HorizontalDivider(color = colors.border)
        }
    }
    val connecting = state is ConnectionState.Connecting && (state as ConnectionState.Connecting).attempt == 0u
    AnimatedVisibility(connecting, enter = expandVertically(), exit = shrinkVertically()) {
        LinearProgressIndicator(
            modifier = Modifier.fillMaxWidth().height(2.dp),
            color = colors.accent,
            trackColor = colors.border,
        )
    }
    val problem = when (val s = state) {
        is ConnectionState.Waiting -> s.error
        is ConnectionState.Connecting -> if (s.attempt > 0u) stringResource(R.string.status_connecting) else null
        is ConnectionState.Refused -> s.message
        is ConnectionState.Unreachable -> s.reason
        else -> null
    }
    AnimatedVisibility(problem != null, enter = expandVertically(), exit = shrinkVertically()) {
        val unknownDevice = (state as? ConnectionState.Waiting)?.unknownDevice == true
        val severe = state is ConnectionState.Refused || unknownDevice
        val bg = if (severe) colors.dangerCardBg else colors.warningCardBg
        val tone = if (severe) colors.danger else colors.warning
        Surface(color = bg, modifier = modifier.fillMaxWidth()) {
            Column(Modifier.fillMaxWidth()) {
                Row(
                    Modifier.padding(start = 16.dp, end = 8.dp, top = 8.dp, bottom = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        Icons.Outlined.CloudOff,
                        contentDescription = null,
                        modifier = Modifier.size(18.dp),
                        tint = tone,
                    )
                    Column(Modifier.weight(1f).padding(horizontal = 12.dp)) {
                        Text(
                            stringResource(R.string.banner_cant_reach, pairing?.hostName ?: ""),
                            style = MaterialTheme.typography.titleSmall,
                            color = colors.text,
                        )
                        Text(
                            problem.orEmpty(),
                            style = MaterialTheme.typography.bodySmall,
                            color = colors.textMuted,
                        )
                    }
                    val tailscale = remember {
                        context.packageManager.getLaunchIntentForPackage(TAILSCALE_PACKAGE)
                    }
                    when {
                        // Only on the user's word: a refusal is unauthenticated.
                        severe -> TextButton(onClick = { confirmUnpair = true }) {
                            Text(stringResource(R.string.action_pair_again), color = tone)
                        }
                        !tailscaleOn && tailscale != null && pairing?.hasTailnet == true -> TextButton(onClick = {
                            context.startActivity(tailscale.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                        }) { Text(stringResource(R.string.action_open_tailscale), color = tone) }
                        else -> TextButton(onClick = { hub.retry() }) {
                            Text(stringResource(R.string.action_retry), color = tone)
                        }
                    }
                }
                HorizontalDivider(color = tone.copy(alpha = 0.35f))
            }
        }
    }
}

private const val TAILSCALE_PACKAGE = "com.tailscale.ipn"

/**
 * A thread's state at a glance, matching desktop `plugins/sidebar`:
 * amber dot when waiting on input, pulsing sand dot while working,
 * green dot when finished unseen.
 */
@Composable
fun ThreadStatusIcon(thread: ThreadInfo, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    Box(modifier.size(20.dp), contentAlignment = Alignment.Center) {
        when {
            thread.needsInput -> {
                val cd = stringResource(R.string.cd_needs_input)
                Box(
                    Modifier
                        .semantics { contentDescription = cd }
                        .size(8.dp)
                        .clip(CircleShape)
                        .background(colors.warning),
                )
            }
            thread.running -> PulsingDot(
                color = colors.accent,
                size = 8.dp,
                contentDescription = stringResource(R.string.cd_working),
            )
            thread.unseen -> {
                val cd = stringResource(R.string.cd_unseen)
                Box(
                    Modifier
                        .semantics { contentDescription = cd }
                        .size(8.dp)
                        .clip(CircleShape)
                        .background(colors.success),
                )
            }
        }
    }
}

/**
 * Up to two uppercase initials for a project name, matching desktop
 * `plugins/sdk/src/el.rs::project_initials`.
 */
fun projectInitials(name: String): String {
    val words = mutableListOf<StringBuilder>()
    var prev: Char? = null
    for (c in name) {
        if (c.isLetterOrDigit()) {
            val newWord = prev == null || !prev.isLetterOrDigit() || (prev.isLowerCase() && c.isUpperCase())
            if (words.isNotEmpty() && !newWord) {
                words.last().append(c)
            } else {
                words.add(StringBuilder().append(c))
            }
        }
        prev = c
    }
    val letters = when (words.size) {
        0 -> "?"
        1 -> words[0].take(2).toString()
        else -> "${words[0][0]}${words[1][0]}"
    }
    return letters.uppercase()
}

/**
 * Deterministic series index (0..6, excluding neutral grey series-8) matching
 * desktop `plugins/sdk/src/el.rs::project_color` (FNV-1a + Murmur3 finalizer).
 */
fun projectSeriesIndex(name: String): Int {
    var hash = 0x811c9dc5u
    for (b in name.toByteArray(Charsets.UTF_8)) {
        hash = (hash xor (b.toUInt() and 0xFFu)) * 0x01000193u
    }
    hash = hash xor (hash shr 16)
    hash *= 0x85ebca6bu
    hash = hash xor (hash shr 13)
    hash *= 0xc2b2ae35u
    hash = hash xor (hash shr 16)
    return (hash % 7u).toInt()
}

/** A project's icon from the Mac, or its deterministic 2-letter series tile. */
@Composable
fun ProjectAvatar(project: ProjectInfo, size: Dp = 36.dp) {
    val colors = HalTheme.colors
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
        val seriesColor = colors.series[projectSeriesIndex(project.name)]
        val initials = remember(project.name) { projectInitials(project.name) }
        Box(
            Modifier
                .size(size)
                .clip(shape)
                .background(seriesColor.copy(alpha = 0.20f)),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                initials,
                fontSize = (size.value * 0.40f).sp,
                lineHeight = (size.value * 0.42f).sp,
                fontWeight = FontWeight.Bold,
                color = seriesColor,
                maxLines = 1,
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
    val colors = HalTheme.colors
    val shape = RoundedCornerShape(8.dp)
    var viewing by remember { mutableStateOf(false) }
    AsyncImage(
        model = HalImage(ref),
        contentDescription = stringResource(R.string.cd_image),
        contentScale = ContentScale.Crop,
        modifier = modifier
            .size(size)
            .clip(shape)
            .background(colors.codeBg.compositeOver(colors.appBg))
            .border(1.dp, colors.border, shape)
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
    val colors = HalTheme.colors
    Column(
        modifier.fillMaxSize().padding(32.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            title,
            style = MaterialTheme.typography.titleMedium,
            color = colors.textMuted,
        )
        if (body != null) {
            Text(
                body,
                style = MaterialTheme.typography.bodyMedium,
                color = colors.textFaint,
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
    val colors = HalTheme.colors
    Row(modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Icon(
            Icons.Outlined.Schedule,
            null,
            Modifier.size(16.dp),
            tint = colors.textFaint,
        )
        Column(Modifier.weight(1f).padding(horizontal = 8.dp)) {
            Text(
                text,
                style = MaterialTheme.typography.bodyMedium,
                color = colors.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                stringResource(R.string.pending_waiting),
                style = MaterialTheme.typography.bodySmall,
                color = colors.textMuted,
            )
        }
        TextButton(onClick = onCancel) {
            Text(stringResource(R.string.action_cancel), color = colors.accent)
        }
    }
}
