package com.halicarnassus.android.ui

import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelStore
import androidx.lifecycle.ViewModelStoreOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.LocalViewModelStoreOwner
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.lifecycle.viewmodel.navigation3.rememberViewModelStoreNavEntryDecorator
import androidx.navigation3.runtime.NavKey
import androidx.navigation3.runtime.entryProvider
import androidx.navigation3.runtime.rememberNavBackStack
import androidx.navigation3.runtime.rememberSaveableStateHolderNavEntryDecorator
import androidx.navigation3.ui.NavDisplay
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Hub
import com.halicarnassus.android.data.Startup
import kotlinx.serialization.Serializable

@Serializable
data object ProjectsKey : NavKey

@Serializable
data class ThreadsKey(val project: String) : NavKey

@Serializable
data class ThreadKey(val thread: String) : NavKey

@Serializable
data class NewThreadKey(val project: String) : NavKey

@Serializable
data object SettingsKey : NavKey

/** Material 3 emphasized decelerate curve for native screen transitions. */
private val NavEasing = CubicBezierEasing(0.05f, 0.7f, 0.1f, 1.0f)
private const val PUSH_MS = 320
private const val POP_MS = 280
private const val SWIPE_EDGE_RIGHT = 1

private fun slideSpec(ms: Int) = tween<IntOffset>(durationMillis = ms, easing = NavEasing)
private fun linearSlideSpec(ms: Int) = tween<IntOffset>(durationMillis = ms, easing = LinearEasing)

/**
 * The ViewModels of one pairing's screens. It lives in the activity's store
 * (so it survives rotation) and is emptied when the pairing ends or changes:
 * leaving the paired UI doesn't pop its back stack, so without this its
 * screens' ViewModels (open threads, drafts) would outlive the pairing and be
 * handed back after the next one.
 */
class PairedScope : ViewModel(), ViewModelStoreOwner {
    override val viewModelStore = ViewModelStore()
    var pairing: String? = null
        private set

    /** Empty the store if `pairing` isn't the one it holds screens for. */
    fun use(pairing: String?) {
        if (this.pairing != pairing) {
            viewModelStore.clear()
            this.pairing = pairing
        }
    }

    override fun onCleared() = viewModelStore.clear()
}

/** Pairing until paired, then projects → threads → a thread (plus settings). */
@Composable
fun HalAppUi(
    hub: Hub,
    themeChoice: HalThemeChoice,
    onChooseTheme: (HalThemeChoice) -> Unit,
    appIcon: HalAppIcon,
    onChooseAppIcon: (HalAppIcon) -> Unit,
) {
    val startup by hub.startup.collectAsStateWithLifecycle()
    val pairing by hub.pairing.collectAsStateWithLifecycle()
    val pairingWith by hub.pairingWith.collectAsStateWithLifecycle()
    val scope: PairedScope = viewModel()
    var showAppearance by rememberSaveable { mutableStateOf(false) }

    when (val s = startup) {
        Startup.Loading -> return Box(
            Modifier.fillMaxSize().halCanvasBackground(HalTheme.colors),
            contentAlignment = Alignment.Center,
        ) {
            PulsingDot(size = 10.dp)
        }
        is Startup.KeyProblem -> return KeyProblem(s.message, hub::loadPairing, hub::forgetStored)
        Startup.Ready -> {}
    }

    val paired = pairing?.deviceId?.takeIf { pairingWith == null }
    scope.use(paired)
    if (paired == null) {
        PairScreen(hub, appIcon = appIcon, onOpenAppearance = { showAppearance = true })
        if (showAppearance) {
            AppearanceSheet(
                choice = themeChoice,
                onSelect = onChooseTheme,
                appIcon = appIcon,
                onSelectAppIcon = onChooseAppIcon,
                onDismiss = { showAppearance = false },
            )
        }
    } else {
        CompositionLocalProvider(LocalViewModelStoreOwner provides scope) {
            key(paired) {
                PairedNav(
                    hub = hub,
                    themeChoice = themeChoice,
                    onChooseTheme = onChooseTheme,
                    appIcon = appIcon,
                    onChooseAppIcon = onChooseAppIcon,
                )
            }
        }
    }
}

@Composable
private fun PairedNav(
    hub: Hub,
    themeChoice: HalThemeChoice,
    onChooseTheme: (HalThemeChoice) -> Unit,
    appIcon: HalAppIcon,
    onChooseAppIcon: (HalAppIcon) -> Unit,
) {
    val backStack = rememberNavBackStack(ProjectsKey)
    val back: () -> Unit = { if (backStack.size > 1) backStack.removeAt(backStack.lastIndex) }
    val modalMetadata =
        NavDisplay.transitionSpec {
            (slideInVertically(slideSpec(PUSH_MS)) { it } togetherWith ExitTransition.KeepUntilTransitionsFinished)
                .apply { targetContentZIndex = 1f }
        } +
            NavDisplay.popTransitionSpec {
                (EnterTransition.None togetherWith slideOutVertically(slideSpec(POP_MS)) { it })
                    .apply { targetContentZIndex = -1f }
            } +
            NavDisplay.predictivePopTransitionSpec {
                (EnterTransition.None togetherWith slideOutVertically(linearSlideSpec(POP_MS)) { it })
                    .apply { targetContentZIndex = -1f }
            }

    NavDisplay(
        backStack = backStack,
        onBack = back,
        entryDecorators = listOf(
            rememberSaveableStateHolderNavEntryDecorator(),
            rememberViewModelStoreNavEntryDecorator(),
        ),
        transitionSpec = {
            (
                slideInHorizontally(slideSpec(PUSH_MS)) { it } togetherWith
                    (slideOutHorizontally(slideSpec(PUSH_MS)) { -it / 5 } + fadeOut(tween(240), targetAlpha = 0.85f))
                ).apply { targetContentZIndex = 1f }
        },
        popTransitionSpec = {
            (
                (slideInHorizontally(slideSpec(POP_MS)) { -it / 5 } + fadeIn(tween(220), initialAlpha = 0.85f)) togetherWith
                    slideOutHorizontally(slideSpec(POP_MS)) { it }
                ).apply { targetContentZIndex = -1f }
        },
        predictivePopTransitionSpec = { edge ->
            // Horizontal slide tracking the back swipe without shrinking/zooming the screen.
            val dir = if (edge == SWIPE_EDGE_RIGHT) -1 else 1
            (
                (slideInHorizontally(linearSlideSpec(POP_MS)) { -dir * (it / 5) } + fadeIn(tween(POP_MS, easing = LinearEasing), initialAlpha = 0.85f)) togetherWith
                    slideOutHorizontally(linearSlideSpec(POP_MS)) { dir * it }
                ).apply { targetContentZIndex = -1f }
        },
        entryProvider = entryProvider {
            entry<ProjectsKey> {
                ProjectsScreen(
                    hub = hub,
                    onOpenProject = { backStack.add(ThreadsKey(it)) },
                    onOpenSettings = { backStack.add(SettingsKey) },
                )
            }
            entry<ThreadsKey> { key ->
                ThreadsScreen(
                    hub,
                    key.project,
                    onBack = back,
                    onOpenThread = { backStack.add(ThreadKey(it)) },
                    onNewThread = { backStack.add(NewThreadKey(key.project)) },
                )
            }
            entry<ThreadKey> { key -> ThreadScreen(hub, key.thread, onBack = back) }
            entry<SettingsKey> {
                SettingsScreen(
                    hub = hub,
                    themeChoice = themeChoice,
                    onChooseTheme = onChooseTheme,
                    appIcon = appIcon,
                    onChooseAppIcon = onChooseAppIcon,
                    onBack = back,
                )
            }
            entry<NewThreadKey>(metadata = modalMetadata) { key ->
                NewThreadScreen(
                    hub,
                    key.project,
                    onClose = back,
                    onStarted = { thread ->
                        // The new thread replaces the form: back goes to the list.
                        backStack.removeAt(backStack.lastIndex)
                        backStack.add(ThreadKey(thread))
                    },
                )
            }
        },
    )
}

/** The Keystore didn't answer at start: the pairing is kept, try again. */
@Composable
private fun KeyProblem(message: String, onRetry: () -> Unit, onForget: () -> Unit) {
    val colors = HalTheme.colors
    var confirm by remember { mutableStateOf(false) }
    if (confirm) {
        AlertDialog(
            onDismissRequest = { confirm = false },
            containerColor = colors.menuBg,
            titleContentColor = colors.text,
            textContentColor = colors.textMuted,
            shape = RoundedCornerShape(12.dp),
            title = { Text(stringResource(R.string.key_problem_forget_title)) },
            text = { Text(stringResource(R.string.key_problem_forget_body)) },
            confirmButton = {
                TextButton(onClick = {
                    confirm = false
                    onForget()
                }) { Text(stringResource(R.string.action_pair_again), color = colors.danger) }
            },
            dismissButton = {
                TextButton(onClick = { confirm = false }) {
                    Text(stringResource(R.string.action_cancel), color = colors.textMuted)
                }
            },
        )
    }
    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Column(
            Modifier.fillMaxSize().padding(32.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text(
                stringResource(R.string.key_problem_title),
                style = MaterialTheme.typography.titleLarge,
                color = colors.text,
            )
            Text(
                stringResource(R.string.key_problem_body, message),
                style = MaterialTheme.typography.bodyMedium,
                color = colors.textMuted,
                textAlign = TextAlign.Center,
            )
            Button(onClick = onRetry, shape = RoundedCornerShape(8.dp)) {
                Text(stringResource(R.string.action_retry))
            }
            TextButton(onClick = { confirm = true }) {
                Text(stringResource(R.string.action_pair_again), color = colors.textMuted)
            }
        }
    }
}
