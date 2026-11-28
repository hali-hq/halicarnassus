package com.halicarnassus.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateCentroid
import androidx.compose.foundation.gestures.calculateCentroidSize
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.BrokenImage
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChanged
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import coil3.compose.AsyncImage
import coil3.compose.AsyncImagePainter
import com.halicarnassus.android.R
import com.halicarnassus.android.data.HalImage
import com.halicarnassus.core.ItemBody
import com.halicarnassus.core.ItemView
import kotlin.math.abs

/**
 * Every picture in a thread's transcript, in order, as the Mac's gallery has
 * them (`plugins/conversation/src/images.rs`): a message's attachments, the
 * pictures tools read or showed, the ones replies link to. Each once.
 */
fun threadImages(items: List<ItemView>): List<String> {
    val seen = LinkedHashSet<String>()
    items.forEach { seen += itemImages(it) }
    return seen.toList()
}

/** The pictures in [range] of [items] (a folded group's), each once. */
fun groupImages(items: List<ItemView>, range: IntRange): List<String> {
    val seen = LinkedHashSet<String>()
    for (i in range) items.getOrNull(i)?.let { seen += itemImages(it) }
    return seen.toList()
}

fun itemImages(item: ItemView): List<String> = when (val body = item.body) {
    is ItemBody.User -> body.images
    is ItemBody.Tool -> body.tool.images
    is ItemBody.Assistant -> body.images
    else -> emptyList()
}

/**
 * Where a thread's pictures open: one full-screen viewer that pages through
 * them all. Kept by the thread's view model, so the viewer stays open on the
 * same picture when the phone rotates or unfolds. [images] lists the thread's
 * pictures now; it's read only when the viewer opens.
 */
@Stable
class GalleryState(private val images: () -> List<String>) {
    /** What the viewer pages through while open: the pictures as they were when it opened. */
    var shown: List<String> by mutableStateOf(emptyList())
        private set

    /** The page on screen (the viewer keeps it up to date as the user swipes). */
    var page: Int by mutableIntStateOf(0)

    var open: Boolean by mutableStateOf(false)
        private set

    /** Open the viewer at [ref], among the thread's pictures (or alone, if it isn't one). */
    fun open(ref: String) {
        val list = images()
        val at = list.indexOf(ref)
        shown = if (at >= 0) list else listOf(ref)
        page = at.coerceAtLeast(0)
        open = true
    }

    fun close() {
        open = false
    }
}

/** The thread's gallery, for thumbnails and image links to open; `null` outside a thread. */
val LocalGallery = compositionLocalOf<GalleryState?> { null }

/** The viewer, while [gallery] is open. */
@Composable
fun GalleryViewer(gallery: GalleryState) {
    if (gallery.open) {
        ImageViewer(gallery.shown, gallery.page, onPage = { gallery.page = it }, onDismiss = gallery::close)
    }
}

/** A row of a thread's pictures, scrolling sideways. */
@Composable
fun ThumbnailStrip(images: List<String>, modifier: Modifier = Modifier, size: Dp = 120.dp) {
    Row(
        modifier.horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        images.forEach { HalThumbnail(it, size) }
    }
}

private const val MAX_ZOOM = 6f
private const val DOUBLE_TAP_ZOOM = 2.5f

/**
 * Pictures full screen: swipe between them, pinch or double-tap to zoom (and
 * drag about while zoomed), tap to hide or show the page count and Close.
 * Back closes it. [onPage] hears each page the user lands on.
 */
@Composable
fun ImageViewer(images: List<String>, start: Int, onDismiss: () -> Unit, onPage: (Int) -> Unit = {}) {
    if (images.isEmpty()) return
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
    ) {
        val pager = rememberPagerState(initialPage = start.coerceIn(0, images.lastIndex)) { images.size }
        var chrome by remember { mutableStateOf(true) }
        // Whether the page on screen is zoomed: then drags pan it, not the pager.
        var zoomed by remember { mutableStateOf(false) }
        val view = LocalView.current
        LaunchedEffect(pager) { snapshotFlow { pager.currentPage }.collect(onPage) }
        Box(Modifier.fillMaxSize().background(Color.Black)) {
            HorizontalPager(
                state = pager,
                userScrollEnabled = !zoomed,
                // A picture can be in a thread twice.
                key = { "$it:${images[it]}" },
                pageSpacing = 16.dp,
                modifier = Modifier.fillMaxSize(),
            ) { page ->
                val current = page == pager.currentPage
                ZoomablePage(
                    ref = images[page],
                    current = current,
                    onZoomed = { if (page == pager.currentPage) zoomed = it },
                    onTap = { chrome = !chrome },
                )
            }
            if (chrome) {
                Box(Modifier.fillMaxWidth().safeDrawingPadding().padding(8.dp)) {
                    if (images.size > 1) {
                        Text(
                            stringResource(R.string.image_page, pager.currentPage + 1, images.size),
                            style = MaterialTheme.typography.labelLarge,
                            color = Color.White,
                            modifier = Modifier
                                .align(Alignment.Center)
                                .background(Color.Black.copy(alpha = 0.55f), RoundedCornerShape(50))
                                .padding(horizontal = 12.dp, vertical = 6.dp),
                        )
                    }
                    IconButton(
                        onClick = {
                            HalHaptics.click(view)
                            onDismiss()
                        },
                        colors = IconButtonDefaults.iconButtonColors(
                            containerColor = Color.Black.copy(alpha = 0.55f),
                            contentColor = Color.White,
                        ),
                        shape = CircleShape,
                        modifier = Modifier.align(Alignment.CenterEnd),
                    ) {
                        Icon(Icons.Outlined.Close, stringResource(R.string.action_close))
                    }
                }
            }
        }
    }
}

/**
 * One picture, fitted, that zooms about the fingers (or the double-tapped
 * point). Gestures move it only past the touch slop, so a tap with a little
 * drift still taps. [current]: it's the page on screen; it tells [onZoomed]
 * whether it's zoomed whenever that changes or it becomes current.
 */
@Composable
private fun ZoomablePage(ref: String, current: Boolean, onZoomed: (Boolean) -> Unit, onTap: () -> Unit) {
    var scale by remember { mutableFloatStateOf(1f) }
    var offset by remember { mutableStateOf(Offset.Zero) }
    var size by remember { mutableStateOf(IntSize.Zero) }
    // Scrolled away: back to fitted. Back on screen: the pager hears how it stands.
    LaunchedEffect(current) {
        if (current) {
            onZoomed(scale > 1f)
        } else {
            scale = 1f
            offset = Offset.Zero
        }
    }
    fun clamp(o: Offset, s: Float): Offset {
        val maxX = size.width * (s - 1f) / 2f
        val maxY = size.height * (s - 1f) / 2f
        return Offset(o.x.coerceIn(-maxX, maxX), o.y.coerceIn(-maxY, maxY))
    }
    fun set(s: Float, o: Offset) {
        scale = s
        offset = if (s <= 1f) Offset.Zero else clamp(o, s)
        onZoomed(s > 1f)
    }
    Box(
        Modifier
            .fillMaxSize()
            .onSizeChanged { size = it }
            .pointerInput(ref) {
                val slop = viewConfiguration.touchSlop
                // Two fingers zoom; one pans only while zoomed, else the pager has it.
                awaitEachGesture {
                    awaitFirstDown(requireUnconsumed = false)
                    var moving = false
                    var zoomed = 1f
                    var panned = Offset.Zero
                    do {
                        val event = awaitPointerEvent()
                        val fingers = event.changes.count { it.pressed }
                        if (fingers > 1 || scale > 1f) {
                            val zoom = event.calculateZoom()
                            val pan = event.calculatePan()
                            if (!moving) {
                                zoomed *= zoom
                                panned += pan
                                val spread = abs(1f - zoomed) * event.calculateCentroidSize(useCurrent = false)
                                moving = spread > slop || panned.getDistance() > slop
                            }
                            if (moving) {
                                val s = (scale * zoom).coerceIn(1f, MAX_ZOOM)
                                val centroid = event.calculateCentroid(useCurrent = false)
                                val pivot = if (centroid == Offset.Unspecified) {
                                    Offset.Zero
                                } else {
                                    centroid - Offset(size.width / 2f, size.height / 2f)
                                }
                                set(s, (offset - pivot) * (s / scale) + pivot + pan)
                                event.changes.forEach { if (it.positionChanged()) it.consume() }
                            }
                        }
                    } while (event.changes.any { it.pressed })
                }
            }
            .pointerInput(ref) {
                detectTapGestures(
                    onTap = { onTap() },
                    onDoubleTap = { at ->
                        if (scale > 1f) {
                            set(1f, Offset.Zero)
                        } else {
                            val center = Offset(size.width / 2f, size.height / 2f)
                            set(DOUBLE_TAP_ZOOM, (center - at) * (DOUBLE_TAP_ZOOM - 1f))
                        }
                    },
                )
            },
        contentAlignment = Alignment.Center,
    ) {
        var state by remember(ref) { mutableStateOf<AsyncImagePainter.State>(AsyncImagePainter.State.Empty) }
        when (state) {
            is AsyncImagePainter.State.Loading, AsyncImagePainter.State.Empty ->
                PulsingDot(color = Color.White.copy(alpha = 0.6f), size = 10.dp)
            is AsyncImagePainter.State.Error -> Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp),
                modifier = Modifier.padding(32.dp),
            ) {
                Icon(
                    Icons.Outlined.BrokenImage,
                    contentDescription = null,
                    tint = Color.White.copy(alpha = 0.6f),
                    modifier = Modifier.size(40.dp),
                )
                Text(
                    stringResource(R.string.image_failed),
                    style = MaterialTheme.typography.bodyMedium,
                    color = Color.White.copy(alpha = 0.7f),
                    textAlign = TextAlign.Center,
                )
            }
            is AsyncImagePainter.State.Success -> Unit
        }
        AsyncImage(
            model = HalImage(ref, LocalHostId.current),
            contentDescription = stringResource(R.string.cd_image),
            contentScale = ContentScale.Fit,
            onState = { state = it },
            modifier = Modifier
                .fillMaxSize()
                .graphicsLayer {
                    scaleX = scale
                    scaleY = scale
                    translationX = offset.x
                    translationY = offset.y
                },
        )
    }
}
