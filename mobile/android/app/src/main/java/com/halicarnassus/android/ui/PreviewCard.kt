package com.halicarnassus.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.PhotoLibrary
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.min
import coil3.compose.AsyncImage
import com.halicarnassus.android.R
import com.halicarnassus.android.data.HalImage
import com.halicarnassus.android.data.thumbnailPx
import com.halicarnassus.core.PictureView
import com.halicarnassus.core.PreviewCardView

/** The widest a card's thumbnail gets: two fill a phone's row, a little over the Mac's 160. */
private val THUMB_MAX = 200.dp
private val THUMB_GAP = 8.dp

/**
 * What an agent showed the user with `hal call preview show`, as the Mac's
 * transcript card draws it (`plugins/conversation/src/preview_card.rs`): a
 * heading, then the pictures, each with its caption under it. Tapping one
 * opens the call's pictures full screen at it; the heading opens them where
 * the call started. On its own row, never folded into a tool group.
 */
@Composable
fun PreviewCard(card: PreviewCardView, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    val gallery = LocalGallery.current
    val view = LocalView.current
    // Without a thread's gallery (never, today), the card's own viewer.
    var viewing by remember { mutableStateOf<Int?>(null) }
    val open = { at: Int ->
        HalHaptics.click(view)
        if (gallery != null) gallery.open(card.galleryPictures(), at) else viewing = at
    }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(6.dp)) {
        val style = MaterialTheme.typography.labelLarge
        // "Preview" muted, the dot faint, the title in full: as the Mac's card
        // and a tool group's header read.
        val heading = buildAnnotatedString {
            withStyle(SpanStyle(color = colors.textMuted)) { append(stringResource(R.string.preview_card_label)) }
            withStyle(SpanStyle(color = colors.textFaint)) { append(" · ") }
            withStyle(SpanStyle(color = colors.text)) { append(card.about) }
        }
        val density = LocalDensity.current
        // On the first line, growing a little with the text (half as fast).
        val lineHeight = with(density) { style.lineHeight.toDp() }
        val iconSize = 17.dp * (1f + (density.fontScale - 1f) / 2f).coerceAtLeast(1f)
        // The row centred in the touch target; the icon on its first line.
        Box(
            Modifier
                .fillMaxWidth()
                .clip(HalTheme.shapes.item)
                .clickable(onClickLabel = stringResource(R.string.action_view_images)) { open(card.start.toInt()) }
                .heightIn(min = 48.dp)
                .padding(horizontal = 4.dp, vertical = 6.dp)
                .semantics(mergeDescendants = true) { heading() },
            contentAlignment = Alignment.CenterStart,
        ) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Box(Modifier.height(lineHeight), contentAlignment = Alignment.Center) {
                    Icon(
                        Icons.Outlined.PhotoLibrary,
                        contentDescription = null,
                        modifier = Modifier.size(iconSize),
                        tint = colors.textMuted,
                    )
                }
                Text(
                    heading,
                    style = style,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
            }
        }
        BoxWithConstraints(Modifier.fillMaxWidth().padding(horizontal = 4.dp)) {
            // Two to a row, filling a phone's width; one picture is half a row.
            // Whole pixels: rounded up, two would overflow the row by one and wrap.
            val half = with(density) { ((maxWidth - THUMB_GAP).toPx() / 2).toInt().toDp() }
            val width = min(THUMB_MAX, half)
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(THUMB_GAP),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                card.pictures.forEachIndexed { i, picture ->
                    CaptionedThumbnail(picture, width) { open(i) }
                }
            }
        }
    }
    viewing?.let { at ->
        ImageViewer(card.galleryPictures(), at, onDismiss = { viewing = null })
    }
}

/** A thumbnail with its caption under it, the thumbnail's width, at most two lines. */
@Composable
private fun CaptionedThumbnail(picture: PictureView, width: Dp, onClick: () -> Unit) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.card
    val image = stringResource(R.string.cd_image)
    // One button, read as its caption (the text below), else "Image".
    Column(
        Modifier
            .width(width)
            .clip(shape)
            .clickable(onClickLabel = stringResource(R.string.action_view_image), onClick = onClick)
            .semantics { if (picture.caption == null) contentDescription = image },
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        AsyncImage(
            model = HalImage(
                picture.image,
                LocalHostId.current,
                thumbnailPx(with(LocalDensity.current) { width.toPx() }),
            ),
            contentDescription = null,
            contentScale = ContentScale.Crop,
            modifier = Modifier
                .size(width, width * 11 / 16)
                .clip(shape)
                .background(colors.codeBg.compositeOver(colors.appBg))
                .border(1.dp, colors.border, shape),
        )
        picture.caption?.let {
            Text(
                it,
                style = MaterialTheme.typography.bodySmall,
                color = colors.textMuted,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(horizontal = 2.dp),
            )
        }
    }
}
