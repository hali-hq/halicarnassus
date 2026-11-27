package com.halicarnassus.android.ui

import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import androidx.annotation.DrawableRes
import androidx.annotation.StringRes
import androidx.compose.foundation.Image
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.halicarnassus.android.MainActivity
import com.halicarnassus.android.R
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Switchable launcher icons matching desktop Settings → Appearance → App icon.
 * Each entry corresponds to an `<activity-alias>` in `AndroidManifest.xml`.
 */
enum class HalAppIcon(
    val aliasSuffix: String,
    @param:StringRes val labelRes: Int,
    @param:DrawableRes val artworkRes: Int,
    val isDefault: Boolean = false,
) {
    ORIGINAL(
        aliasSuffix = ".LauncherOriginal",
        labelRes = R.string.icon_original,
        artworkRes = R.drawable.ic_launcher_fg_original,
        isDefault = true,
    ),
    PALE_BLUE(
        aliasSuffix = ".LauncherPaleBlue",
        labelRes = R.string.icon_pale_blue,
        artworkRes = R.drawable.ic_launcher_fg_pale_blue,
    ),
    BLUEPRINT(
        aliasSuffix = ".LauncherBlueprint",
        labelRes = R.string.icon_blueprint,
        artworkRes = R.drawable.ic_launcher_fg_blueprint,
    ),
    MIDDAY(
        aliasSuffix = ".LauncherMidday",
        labelRes = R.string.icon_midday,
        artworkRes = R.drawable.ic_launcher_fg_midday,
    ),
    GOLDEN_HOUR(
        aliasSuffix = ".LauncherGoldenHour",
        labelRes = R.string.icon_golden_hour,
        artworkRes = R.drawable.ic_launcher_fg_golden_hour,
    ),
    NIGHT(
        aliasSuffix = ".LauncherNight",
        labelRes = R.string.icon_night,
        artworkRes = R.drawable.ic_launcher_fg_night,
    ),
    STORM(
        aliasSuffix = ".LauncherStorm",
        labelRes = R.string.icon_storm,
        artworkRes = R.drawable.ic_launcher_fg_storm,
    );
}

/** Whether a launcher alias is on: what [AppIconStore] reads and writes. */
internal interface LauncherAliases {
    /** Whether the alias is enabled, counting the manifest's default. */
    fun isEnabled(icon: HalAppIcon): Boolean

    /** Whether the alias was enabled explicitly, not just by the manifest's default. */
    fun isExplicitlyEnabled(icon: HalAppIcon): Boolean

    fun setEnabled(icon: HalAppIcon, enabled: Boolean)
}

/**
 * Leaves exactly one alias enabled: [choice]. It enables [choice] before disabling
 * the others, so the app never has zero launcher entries, which launchers would
 * answer by dropping its home-screen shortcuts. Launchers usually move pinned
 * shortcuts across to the new alias.
 */
internal fun LauncherAliases.settle(choice: HalAppIcon) {
    if (!isEnabled(choice)) setEnabled(choice, true)
    for (other in HalAppIcon.entries) {
        if (other != choice && isEnabled(other)) setEnabled(other, false)
    }
}

/**
 * The alias to keep: an explicitly enabled one first (the user's last choice, or
 * the newer of two if the process died mid-switch), then the manifest default.
 */
internal fun LauncherAliases.active(): HalAppIcon =
    HalAppIcon.entries.firstOrNull { isExplicitlyEnabled(it) }
        ?: HalAppIcon.entries.firstOrNull { isEnabled(it) }
        ?: HalAppIcon.ORIGINAL

/**
 * Reads and switches the active launcher `<activity-alias>`. On creation it
 * settles on exactly one, which repairs two left enabled by a switch the
 * process didn't finish.
 */
class AppIconStore internal constructor(private val aliases: LauncherAliases) {
    constructor(context: Context) : this(PackageManagerAliases(context.applicationContext))

    private val _icon = MutableStateFlow(aliases.active().also { aliases.settle(it) })
    val icon: StateFlow<HalAppIcon> = _icon.asStateFlow()

    /** Makes [next] the only enabled alias, even when it's already the current one. */
    fun set(next: HalAppIcon) {
        aliases.settle(next)
        _icon.value = next
    }
}

private class PackageManagerAliases(private val context: Context) : LauncherAliases {
    private val pm: PackageManager = context.packageManager

    // Aliases resolve against the namespace (MainActivity's package), not the
    // application id, so an `applicationIdSuffix` can't break them.
    private val namespace = MainActivity::class.java.`package`!!.name

    private fun state(icon: HalAppIcon) = pm.getComponentEnabledSetting(component(icon))

    override fun isExplicitlyEnabled(icon: HalAppIcon) =
        state(icon) == PackageManager.COMPONENT_ENABLED_STATE_ENABLED

    override fun isEnabled(icon: HalAppIcon): Boolean {
        val state = state(icon)
        return state == PackageManager.COMPONENT_ENABLED_STATE_ENABLED ||
            (state == PackageManager.COMPONENT_ENABLED_STATE_DEFAULT && icon.isDefault)
    }

    override fun setEnabled(icon: HalAppIcon, enabled: Boolean) {
        pm.setComponentEnabledSetting(
            component(icon),
            if (enabled) {
                PackageManager.COMPONENT_ENABLED_STATE_ENABLED
            } else {
                PackageManager.COMPONENT_ENABLED_STATE_DISABLED
            },
            PackageManager.DONT_KILL_APP,
        )
    }

    private fun component(icon: HalAppIcon) =
        ComponentName(context.packageName, "$namespace${icon.aliasSuffix}")
}

/**
 * Displays a variant's full-bleed 108dp adaptive icon artwork zoomed into its
 * 72dp visible launcher viewport, clipped to a rounded tile.
 */
@Composable
fun HalAppIconArtwork(
    icon: HalAppIcon,
    size: Dp,
    cornerRadius: Dp,
    modifier: Modifier = Modifier,
) {
    val colors = HalTheme.colors
    val shape = RoundedCornerShape(cornerRadius)
    Box(
        modifier
            .size(size)
            .clip(shape)
            .border(0.75.dp, colors.borderStrong, shape),
    ) {
        Image(
            painter = painterResource(icon.artworkRes),
            contentDescription = null,
            contentScale = ContentScale.Crop,
            modifier = Modifier
                .fillMaxSize()
                .graphicsLayer {
                    // Map the 108dp full-bleed adaptive canvas into its ~72dp launcher viewport.
                    scaleX = 1.44f
                    scaleY = 1.44f
                },
        )
    }
}
