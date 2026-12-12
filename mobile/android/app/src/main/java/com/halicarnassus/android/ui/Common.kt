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
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.outlined.HelpOutline
import androidx.compose.material.icons.automirrored.outlined.LiveHelp
import androidx.compose.material.icons.automirrored.outlined.ViewSidebar
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.CloudOff
import androidx.compose.material.icons.outlined.NotificationsOff
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material.icons.outlined.Shield
import androidx.compose.material.icons.outlined.SmartToy
import androidx.compose.material.icons.outlined.Terminal
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Snackbar
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBarColors
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.compose.currentStateAsState
import coil3.compose.AsyncImage
import com.halicarnassus.android.R
import com.halicarnassus.android.data.HalImage
import com.halicarnassus.android.data.thumbnailPx
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.ProjectInfo
import com.halicarnassus.core.ThreadInfo
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.temporal.ChronoUnit
import java.util.Locale
import kotlin.math.PI
import kotlin.math.cos
import kotlinx.coroutines.delay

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
 * Top-left navigation button for a foreground screen (Thread, Archived, New thread):
 * on wide screens with a docked left Project Hub, a mirrored sidebar toggle (accented
 * when open); on compact screens (or drawerless threads), a Back arrow.
 */
@Composable
internal fun ForegroundNavIcon(
    onClick: () -> Unit,
    dockedHub: Boolean = false,
    hubOpen: Boolean = false,
    backLabel: Int = R.string.action_back_to_project,
) {
    val colors = HalTheme.colors
    val view = LocalView.current
    IconButton(
        onClick = {
            if (dockedHub) HalHaptics.click(view)
            onClick()
        },
        modifier = Modifier.size(48.dp),
    ) {
        if (dockedHub) {
            Icon(
                Icons.AutoMirrored.Outlined.ViewSidebar,
                contentDescription = stringResource(
                    if (hubOpen) R.string.action_hide_project else R.string.action_show_project,
                ),
                tint = if (hubOpen) colors.accent else colors.textMuted,
                modifier = Modifier.graphicsLayer { scaleX = -1f },
            )
        } else {
            Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(backLabel))
        }
    }
}

/**
 * Whether system animator duration scale is non-zero. Provided once at [HalTheme]
 * so mounted [PulsingDot] instances share one [ContentObserver] instead of one each.
 */
val LocalAnimatorScaleEnabled = compositionLocalOf { true }

/**
 * Whether the enclosing surface is visible on screen (not occluded by a foreground
 * pane, a closed drawer, or a full-screen viewer). Indicators pause when false so
 * occluded layers never keep an LTPO OLED display locked at 60-120 Hz.
 */
val LocalSurfaceVisible = compositionLocalOf { true }

/** Whether the device uses a 24-hour clock. Provided once at [HalTheme]. */
val LocalIs24HourFormat = compositionLocalOf { true }

internal const val PULSE_STEP_MS = 100L
internal const val PULSE_STEPS_PER_CYCLE = 14
internal const val PULSE_STATIC_ALPHA = 0.85f

/**
 * Whether a pulsing or indeterminate indicator should animate: requires the
 * surface to be visible, system animator scale > 0, and the lifecycle to be
 * at least [Lifecycle.State.RESUMED].
 */
internal fun shouldAnimatePulse(
    surfaceVisible: Boolean,
    animatorScaleEnabled: Boolean,
    lifecycleState: Lifecycle.State,
): Boolean = surfaceVisible && animatorScaleEnabled && lifecycleState.isAtLeast(Lifecycle.State.RESUMED)

/** Smooth cosine wave between 0.25 and 1.0 over [PULSE_STEPS_PER_CYCLE] steps (~1.4 s at 10 fps). */
internal fun pulseAlphaForStep(step: Int): Float {
    val phase = Math.floorMod(step, PULSE_STEPS_PER_CYCLE).toDouble() / PULSE_STEPS_PER_CYCLE.toDouble()
    val t = (1.0 - cos(2.0 * PI * phase)) * 0.5
    return (0.25 + 0.75 * t).toFloat()
}

/** Observes Android's `ANIMATOR_DURATION_SCALE` once for the enclosing root. */
@Composable
internal fun rememberAnimatorScaleEnabled(): Boolean {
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
    return animationsOn
}

/**
 * Hali's signature calm pulsing activity dot (`ui::spinner()` on desktop:
 * 8px accent dot, alpha 0.25 ↔ 1.0). Steps at ~10 fps in a coroutine and
 * reads the alpha only in the draw phase (`graphicsLayer`) so running dots
 * never recompose and never lock 120 Hz LTPO displays. Pauses automatically
 * when occluded, backgrounded, or when reduced motion is enabled.
 */
@Composable
fun PulsingDot(
    modifier: Modifier = Modifier,
    color: Color = HalTheme.colors.accent,
    size: Dp = 8.dp,
    contentDescription: String? = null,
) {
    val surfaceVisible = LocalSurfaceVisible.current
    val animationsOn = LocalAnimatorScaleEnabled.current
    val lifecycleState by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    val animate = shouldAnimatePulse(surfaceVisible, animationsOn, lifecycleState)
    val alphaState = remember { mutableFloatStateOf(PULSE_STATIC_ALPHA) }
    LaunchedEffect(animate) {
        if (!animate) {
            alphaState.floatValue = PULSE_STATIC_ALPHA
            return@LaunchedEffect
        }
        var step = 0
        while (true) {
            alphaState.floatValue = pulseAlphaForStep(step)
            step = (step + 1) % PULSE_STEPS_PER_CYCLE
            delay(PULSE_STEP_MS)
        }
    }
    val semantic = if (contentDescription != null) {
        Modifier.semantics { this.contentDescription = contentDescription }
    } else {
        Modifier
    }
    Box(
        modifier
            .then(semantic)
            .size(size)
            .graphicsLayer { alpha = alphaState.floatValue }
            .clip(HalTheme.shapes.pill)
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
            .clip(HalTheme.shapes.badge)
            .background(bg)
            .padding(horizontal = 7.dp, vertical = 3.dp),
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
 * bar. Nothing while connected. Callers draw it over the top of their content
 * (a Box), so it takes no room: coming and going it never moves a row under a
 * finger about to tap (#592).
 */
@Composable
fun ConnectionBanner(
    machine: Machine,
    modifier: Modifier = Modifier,
    /** Drawn in the banner under its words, while it shows (what waits to send). */
    below: (@Composable () -> Unit)? = null,
) {
    // One column: callers draw it in a Box over the top of their content.
    Column(modifier.fillMaxWidth()) { ConnectionBannerRows(machine, below) }
}

/** What the connection banner says is wrong with [state]: null while it doesn't show. */
@Composable
fun connectionProblem(state: ConnectionState): String? = when (state) {
    is ConnectionState.Waiting -> state.error
    is ConnectionState.Connecting -> if (state.attempt > 0u) stringResource(R.string.status_connecting) else null
    is ConnectionState.Refused -> state.message
    is ConnectionState.Unreachable -> state.reason
    else -> null
}

@Composable
private fun ConnectionBannerRows(
    machine: Machine,
    below: (@Composable () -> Unit)?,
    modifier: Modifier = Modifier,
) {
    val colors = HalTheme.colors
    val state by machine.connection.collectAsStateWithLifecycle()
    val tailscaleOn by machine.tailscaleOn.collectAsStateWithLifecycle()
    val pairing by machine.pairing.collectAsStateWithLifecycle()
    val context = LocalContext.current
    var confirmUnpair by remember { mutableStateOf(false) }
    if (confirmUnpair) {
        AlertDialog(
            onDismissRequest = { confirmUnpair = false },
            containerColor = colors.menuBg,
            titleContentColor = colors.text,
            textContentColor = colors.textMuted,
            shape = HalTheme.shapes.menu,
            title = { Text(stringResource(R.string.unpair_title)) },
            text = { Text(stringResource(R.string.unpair_body, pairing?.hostName ?: "")) },
            confirmButton = {
                TextButton(onClick = {
                    confirmUnpair = false
                    machine.unpair()
                }) { Text(stringResource(R.string.action_unpair), color = colors.danger) }
            },
            dismissButton = {
                TextButton(onClick = { confirmUnpair = false }) {
                    Text(stringResource(R.string.action_cancel), color = colors.textMuted)
                }
            },
        )
    }
    val problemNote by machine.problem.collectAsStateWithLifecycle()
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
    val surfaceVisible = LocalSurfaceVisible.current
    val animationsOn = LocalAnimatorScaleEnabled.current
    val lifecycleState by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    val animateBanner = shouldAnimatePulse(surfaceVisible, animationsOn, lifecycleState)
    AnimatedVisibility(connecting, enter = expandVertically(), exit = shrinkVertically()) {
        if (animateBanner) {
            LinearProgressIndicator(
                modifier = Modifier.fillMaxWidth().height(2.dp),
                color = colors.accent,
                trackColor = colors.border,
            )
        } else {
            Box(Modifier.fillMaxWidth().height(2.dp).background(colors.border))
        }
    }
    val problem = connectionProblem(state)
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
                        else -> TextButton(onClick = { machine.retry() }) {
                            Text(stringResource(R.string.action_retry), color = tone)
                        }
                    }
                }
                below?.invoke()
                HorizontalDivider(color = tone.copy(alpha = 0.35f))
            }
        }
    }
}

private const val TAILSCALE_PACKAGE = "com.tailscale.ipn"
/**
 * Static dotted circle matching desktop's `circle-dashed` icon for active turns.
 */
@Composable
fun DottedCircleIcon(
    color: Color,
    size: Dp,
    modifier: Modifier = Modifier,
    contentDescription: String? = null,
) {
    val semanticsMod = if (contentDescription != null) {
        modifier.semantics { this.contentDescription = contentDescription }
    } else {
        modifier
    }
    Canvas(semanticsMod.size(size)) { drawDashedRing(color) }
}

/**
 * Static ring of dashes around a dot, matching desktop's `circle-dashed-dot`:
 * an idle thread whose subthreads are working. The dashes are faint, the
 * centre dot is full [color].
 */
@Composable
fun NestedRingIcon(
    color: Color,
    size: Dp,
    modifier: Modifier = Modifier,
    contentDescription: String? = null,
) {
    val semanticsMod = if (contentDescription != null) {
        modifier.semantics { this.contentDescription = contentDescription }
    } else {
        modifier
    }
    Canvas(semanticsMod.size(size)) {
        drawDashedRing(color.copy(alpha = 0.52f))
        // r = 3.3 on the desktop icon's 24×24 grid.
        drawCircle(color, radius = this.size.minDimension * (3.3f / 24f))
    }
}

/** The 8 round-capped dashes of desktop's `circle-dashed` icon, filling the canvas. */
private fun DrawScope.drawDashedRing(color: Color) {
    val stroke = (size.minDimension * 0.14f).coerceAtLeast(1.3.dp.toPx())
    val inset = stroke / 2f
    val topLeft = Offset(inset, inset)
    val arcSize = Size(size.width - stroke, size.height - stroke)
    val strokeStyle = Stroke(width = stroke, cap = StrokeCap.Round)
    val segments = 8
    val step = 360f / segments
    val sweep = step * 0.30f
    for (i in 0 until segments) {
        drawArc(
            color = color,
            startAngle = -90f - sweep / 2f + i * step,
            sweepAngle = sweep,
            useCenter = false,
            topLeft = topLeft,
            size = arcSize,
            style = strokeStyle,
        )
    }
}

/**
 * Quiet orthogonal chips for idle threads with running background subagents or
 * shell commands, matching desktop `plugins/sidebar`.
 */
@Composable
fun BackgroundStatusChips(thread: ThreadInfo, modifier: Modifier = Modifier) {
    if (thread.running || (thread.bgAgents <= 0 && thread.bgCommands <= 0)) return
    val colors = HalTheme.colors
    val purple = colors.series.getOrElse(2) { colors.info }
    Row(
        modifier,
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        if (thread.bgAgents > 0) {
            val cd = pluralStringResource(R.plurals.cd_bg_agents, thread.bgAgents, thread.bgAgents)
            Row(
                Modifier
                    .clearAndSetSemantics { contentDescription = cd }
                    .clip(HalTheme.shapes.badge)
                    .background(purple.copy(alpha = 0.14f))
                    .border(1.dp, colors.borderStrong, HalTheme.shapes.badge)
                    .padding(horizontal = 5.dp, vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Icon(Icons.Outlined.SmartToy, contentDescription = null, tint = purple, modifier = Modifier.size(11.dp))
                Text(
                    thread.bgAgents.toString(),
                    style = MaterialTheme.typography.labelSmall,
                    color = purple,
                    maxLines = 1,
                )
            }
        }
        if (thread.bgCommands > 0) {
            val cd = pluralStringResource(R.plurals.cd_bg_commands, thread.bgCommands, thread.bgCommands)
            Row(
                Modifier
                    .clearAndSetSemantics { contentDescription = cd }
                    .clip(HalTheme.shapes.badge)
                    .background(colors.surfaceRaised)
                    .border(1.dp, colors.borderStrong, HalTheme.shapes.badge)
                    .padding(horizontal = 5.dp, vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Icon(Icons.Outlined.Terminal, contentDescription = null, tint = colors.textMuted, modifier = Modifier.size(11.dp))
                Text(
                    thread.bgCommands.toString(),
                    style = MaterialTheme.typography.labelSmall,
                    color = colors.textMuted,
                    maxLines = 1,
                )
            }
        }
    }
}

/**
 * A thread's turn state at a glance, matching desktop `plugins/sidebar`:
 * amber question/shield when waiting on input, static blue dotted circle while
 * working, green circled check when finished unseen. An idle thread also shows
 * its [subthreads]' state: amber question/shield when one waits, else a blue
 * nested ring when some work, beside the check when it has one.
 */
@Composable
fun ThreadStatusIcon(
    thread: ThreadInfo,
    modifier: Modifier = Modifier,
    size: Dp = 22.dp,
    subthreads: SubthreadCounts = SubthreadCounts(),
) {
    val colors = HalTheme.colors
    val iconSize = if (size <= 16.dp) 14.dp else 16.dp
    if (thread.needsInput || thread.running) {
        Box(modifier.size(size), contentAlignment = Alignment.Center) {
            if (thread.needsInput) {
                InputNeedIcon(thread.pendingQuestion, iconSize, subthread = false)
            } else {
                DottedCircleIcon(
                    color = colors.info,
                    size = iconSize,
                    contentDescription = stringResource(R.string.cd_working),
                )
            }
        }
        return
    }
    // Two marks side by side need more than the square.
    Row(
        modifier.height(size).widthIn(min = size),
        horizontalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        when {
            subthreads.needsInput > 0 -> InputNeedIcon(subthreads.hasQuestion, iconSize, subthread = true)
            // Decorative: callers show "N subthreads working" as text beside it.
            subthreads.working > 0 -> NestedRingIcon(color = colors.info, size = iconSize)
        }
        if (thread.unseen) {
            Icon(
                imageVector = Icons.Outlined.CheckCircle,
                contentDescription = stringResource(R.string.cd_unseen),
                tint = colors.success,
                modifier = Modifier.size(iconSize),
            )
        }
    }
}

/** Rose speech bubble with a question mark: the thread's last turn asked the user something. */
@Composable
fun AskedMark(modifier: Modifier = Modifier, size: Dp = 22.dp) {
    Box(modifier.size(size), contentAlignment = Alignment.Center) {
        Icon(
            Icons.AutoMirrored.Outlined.LiveHelp,
            contentDescription = stringResource(R.string.cd_asked),
            tint = HalTheme.colors.asked,
            modifier = Modifier.size(if (size <= 16.dp) 14.dp else 16.dp),
        )
    }
}

/** Amber question (a pending question) or shield (a permission), for a thread or one of its subthreads. */
@Composable
private fun InputNeedIcon(question: Boolean, size: Dp, subthread: Boolean) {
    val cd = stringResource(
        when {
            subthread && question -> R.string.cd_subthread_waiting_answer
            subthread -> R.string.cd_subthread_waiting_permission
            question -> R.string.cd_waiting_answer
            else -> R.string.cd_waiting_permission
        },
    )
    Icon(
        imageVector = if (question) Icons.AutoMirrored.Outlined.HelpOutline else Icons.Outlined.Shield,
        contentDescription = cd,
        tint = HalTheme.colors.warning,
        modifier = Modifier.size(size),
    )
}

/**
 * Quiet muted-bell indicator for threads running in background mode,
 * matching desktop `plugins/sidebar` and `plugins/conversation`.
 */
@Composable
fun BackgroundThreadIcon(modifier: Modifier = Modifier, size: Dp = 14.dp) {
    Icon(
        imageVector = Icons.Outlined.NotificationsOff,
        contentDescription = stringResource(R.string.cd_background_thread),
        tint = HalTheme.colors.textFaint,
        modifier = modifier.size(size),
    )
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

/**
 * The Mac whose screen this is (its id): images load from it. Set around
 * each Mac's drawer panel, conversation and new-thread form.
 */
val LocalHostId = staticCompositionLocalOf { "" }

/** A project's icon from the Mac, or its deterministic 2-letter series tile; the "No project" group's dashed folder. */
@Composable
fun ProjectAvatar(project: ProjectInfo, size: Dp = 40.dp) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.iconFor(size)
    val icon = project.icon
    if (project.projectless) {
        NoProjectIcon(size)
    } else if (icon != null) {
        AsyncImage(
            model = HalImage(icon, LocalHostId.current),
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
            val density = LocalDensity.current
            Text(
                initials,
                fontSize = with(density) { (size * 0.40f).toSp() },
                lineHeight = with(density) { (size * 0.42f).toSp() },
                fontWeight = FontWeight.Bold,
                color = seriesColor,
                maxLines = 1,
            )
        }
    }
}

/**
 * The "No project" group's icon, as the Mac's sidebar draws it: a folder's
 * outline in dashes (a folder that isn't there), on a faint tile where a
 * project's avatar goes.
 */
@Composable
fun NoProjectIcon(size: Dp = 40.dp) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.iconFor(size)
    val strokeColor = colors.textMuted
    Box(
        Modifier.size(size).clip(shape).background(strokeColor.copy(alpha = 0.10f)),
        contentAlignment = Alignment.Center,
    ) {
        Spacer(
            Modifier
                .size(size * 0.6f)
                .drawWithCache {
                    // The Mac's 16-unit outline, scaled to the box.
                    val u = this.size.width / 16f
                    val outline = Path().apply {
                        moveTo(1.5f * u, 13.5f * u)
                        lineTo(1.5f * u, 2.5f * u)
                        lineTo(6f * u, 2.5f * u)
                        lineTo(7.5f * u, 4f * u)
                        lineTo(14.5f * u, 4f * u)
                        lineTo(14.5f * u, 13.5f * u)
                        close()
                    }
                    val dashStyle = Stroke(
                        width = 1.2f * u,
                        pathEffect = PathEffect.dashPathEffect(floatArrayOf(2f * u, 1.5f * u)),
                    )
                    onDrawBehind {
                        drawPath(outline, color = strokeColor, style = dashStyle)
                    }
                },
        )
    }
}

/** Whether [path] is the "No project" group's key rather than a folder. */
fun isProjectlessKey(path: String?): Boolean = path == PROJECTLESS_KEY

/** The "No project" group's key (the core's `projectlessKey()`), read once. */
val PROJECTLESS_KEY: String by lazy { com.halicarnassus.core.projectlessKey() }

/** "5 min. ago" for Unix seconds. */
fun relativeTime(seconds: Long): String = DateUtils.getRelativeTimeSpanString(
    seconds * 1000,
    System.currentTimeMillis(),
    DateUtils.MINUTE_IN_MILLIS,
    DateUtils.FORMAT_ABBREV_RELATIVE,
).toString()

/**
 * How long ago [seconds] (Unix) was, as a list shows it: `now`, `12m`, `2h`,
 * `3d`; `null` from a week on, for a date instead.
 */
internal fun shortAge(seconds: Long, nowSeconds: Long): String? {
    val ago = (nowSeconds - seconds).coerceAtLeast(0)
    return when {
        ago < 60 -> "now"
        ago < 3600 -> "${ago / 60}m"
        ago < 86_400 -> "${ago / 3600}h"
        ago < 7 * 86_400 -> "${ago / 86_400}d"
        else -> null
    }
}

/** [shortAge], or the day and month ("20 Nov") from a week on. */
fun shortRelativeTime(seconds: Long): String {
    val now = System.currentTimeMillis()
    return shortAge(seconds, now / 1000) ?: DateUtils.formatDateTime(
        null,
        seconds * 1000,
        DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_NO_YEAR or DateUtils.FORMAT_ABBREV_MONTH,
    )
}

private val FMT_24H: DateTimeFormatter = DateTimeFormatter.ofPattern("HH:mm", Locale.ROOT)
private val FMT_12H: DateTimeFormatter = DateTimeFormatter.ofPattern("h:mm a")
private val FMT_WEEKDAY: DateTimeFormatter = DateTimeFormatter.ofPattern("EEE")
private val FMT_MONTH_DAY: DateTimeFormatter = DateTimeFormatter.ofPattern("MMM d")
private val FMT_MONTH_DAY_YEAR: DateTimeFormatter = DateTimeFormatter.ofPattern("MMM d yyyy")

/**
 * Transcript timestamp matching desktop `plugins/conversation/src/time.rs`:
 * "14:32" today, "Yesterday 14:32", "Mon 14:32" this past week, "Nov 21,
 * 14:32" this year, else "Nov 21 2025, 14:32" (using 12-hour clock when
 * [is24Hour] is false). Returns empty string for out-of-range epoch seconds.
 */
internal fun formatTranscriptTime(
    seconds: Long,
    nowSeconds: Long,
    zone: ZoneId = ZoneId.systemDefault(),
    is24Hour: Boolean = true,
    locale: Locale = Locale.getDefault(),
    formatYesterday: (String) -> String = { "Yesterday $it" },
): String {
    val then = runCatching { Instant.ofEpochSecond(seconds).atZone(zone) }.getOrNull() ?: return ""
    val today = runCatching { Instant.ofEpochSecond(nowSeconds).atZone(zone) }.getOrNull() ?: return ""
    val clock = then.format(if (is24Hour) FMT_24H else FMT_12H.withLocale(locale))
    return when (ChronoUnit.DAYS.between(then.toLocalDate(), today.toLocalDate())) {
        0L -> clock
        1L -> formatYesterday(clock)
        in 2L..6L -> "${then.format(FMT_WEEKDAY.withLocale(locale))} $clock"
        else -> if (then.year == today.year) {
            "${then.format(FMT_MONTH_DAY.withLocale(locale))}, $clock"
        } else {
            "${then.format(FMT_MONTH_DAY_YEAR.withLocale(locale))}, $clock"
        }
    }
}

/** Formatted timestamp for a transcript turn-end divider, respecting system 12/24-hour clock. */
@Composable
fun transcriptTime(seconds: Long): String {
    val resources = LocalResources.current
    val is24Hour = LocalIs24HourFormat.current
    return remember(seconds, is24Hour, resources) {
        formatTranscriptTime(
            seconds = seconds,
            nowSeconds = System.currentTimeMillis() / 1000L,
            is24Hour = is24Hour,
            formatYesterday = { clock -> resources.getString(R.string.time_yesterday_at, clock) },
        )
    }
}

/**
 * An image from the Mac, tappable to view full screen: in a thread, among all
 * its pictures ([LocalGallery]); elsewhere, alone.
 */
@Composable
fun HalThumbnail(ref: String, size: Dp, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.card
    val gallery = LocalGallery.current
    var viewing by remember { mutableStateOf(false) }
    val maxPx = thumbnailPx(with(LocalDensity.current) { size.toPx() })
    AsyncImage(
        model = HalImage(ref, LocalHostId.current, maxPx),
        contentDescription = stringResource(R.string.cd_image),
        contentScale = ContentScale.Crop,
        modifier = modifier
            .size(size)
            .clip(shape)
            .background(colors.codeBg.compositeOver(colors.appBg))
            .border(1.dp, colors.border, shape)
            .clickable(onClickLabel = stringResource(R.string.action_view_image)) {
                if (gallery != null) gallery.open(ref) else viewing = true
            },
    )
    if (viewing) ImageViewer(listOf(GalleryPicture(ref)), 0, onDismiss = { viewing = false })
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
 * A message or new thread waiting to go to the Mac (or waiting in the Mac's
 * outbox), with an optional way to cancel it.
 */
@Composable
fun PendingRow(
    text: String,
    onCancel: (() -> Unit)?,
    modifier: Modifier = Modifier,
    subtitle: String = stringResource(R.string.pending_waiting),
    icon: ImageVector = Icons.Outlined.Schedule,
) {
    val colors = HalTheme.colors
    Row(modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Icon(
            icon,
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
                subtitle,
                style = MaterialTheme.typography.bodySmall,
                color = colors.textMuted,
            )
        }
        if (onCancel != null) {
            TextButton(onClick = onCancel) {
                Text(stringResource(R.string.action_cancel), color = colors.accent)
            }
        }
    }
}

/**
 * A [SnackbarHost] in Hali's colors: the menu surface with a border and the
 * accent for its action, in place of Material's inverse surface.
 */
@Composable
fun HalSnackbarHost(state: SnackbarHostState, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    SnackbarHost(state, modifier) { data ->
        // The content form, so the border hugs the snackbar inside its margin.
        Snackbar(
            modifier = Modifier.padding(12.dp).border(1.dp, colors.borderStrong, HalTheme.shapes.control),
            action = data.visuals.actionLabel?.let { label ->
                {
                    TextButton(onClick = data::performAction) { Text(label, color = colors.accent) }
                }
            },
            shape = HalTheme.shapes.control,
            containerColor = colors.menuBg,
            contentColor = colors.text,
        ) { Text(data.visuals.message) }
    }
}

/** When a thread was archived ([at], Unix seconds): "just now", "8m ago", or the date. */
@Composable
fun archivedWhen(at: Long): String {
    val now = System.currentTimeMillis() / 1000
    return when (val age = archivedAge(at, now)) {
        null -> stringResource(R.string.archived_just_now)
        else -> age.ago?.let { stringResource(R.string.archived_ago, it) }
            ?: stringResource(R.string.archived_on, shortRelativeTime(at))
    }
}

/** How long ago [at] was, for [archivedWhen]: `null` under a minute, else [ArchivedAge]. */
internal fun archivedAge(at: Long, nowSeconds: Long): ArchivedAge? {
    if (nowSeconds - at < 60) return null
    return ArchivedAge(shortAge(at, nowSeconds))
}

/** A short age ("8m", "2h", "3d"), or `null` from a week on, when the date reads better. */
internal data class ArchivedAge(val ago: String?)
