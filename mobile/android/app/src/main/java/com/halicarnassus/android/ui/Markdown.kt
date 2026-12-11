package com.halicarnassus.android.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.os.Build
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.InlineTextContent
import androidx.compose.foundation.text.appendInlineContent
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.KeyboardArrowRight
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.Placeholder
import androidx.compose.ui.text.PlaceholderVerticalAlign
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import coil3.SingletonImageLoader
import coil3.compose.AsyncImage
import coil3.request.ImageRequest
import coil3.request.SuccessResult
import com.halicarnassus.android.R
import com.halicarnassus.android.data.HalImage
import com.halicarnassus.android.data.HalImageFetcher
import com.halicarnassus.android.data.thumbnailPx
import com.halicarnassus.core.MdAlign
import com.halicarnassus.core.MdBlock
import com.halicarnassus.core.MdPicture
import com.halicarnassus.core.MdSpan
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Markdown the core parsed, drawn with Compose's own text. */
@Composable
fun Markdown(blocks: List<MdBlock>, modifier: Modifier = Modifier) {
    Column(modifier, verticalArrangement = Arrangement.spacedBy(10.dp)) {
        blocks.forEach { MarkdownBlock(it) }
    }
}

@Composable
private fun MarkdownBlock(block: MdBlock) {
    val colors = HalTheme.colors
    val type = MaterialTheme.typography
    when (block) {
        is MdBlock.Paragraph -> RichText(block.spans, type.bodyLarge)
        is MdBlock.Heading -> RichText(
            block.spans,
            when (block.level.toInt()) {
                1 -> type.headlineSmall
                2 -> type.titleLarge
                3 -> type.titleMedium
                else -> type.titleSmall
            },
        )
        is MdBlock.Code -> {
            val fence = block.fence
            val host = LocalFenceHost.current
            if (fence != null && host != null) {
                FenceBlock(block, fence, host)
            } else {
                CodeBlock(block.code, label = block.language)
            }
        }
        is MdBlock.Quote -> Row(Modifier.height(IntrinsicSize.Min)) {
            Box(
                Modifier
                    .width(2.dp)
                    .fillMaxHeight()
                    .background(colors.borderStrong),
            )
            CompositionLocalProvider(LocalContentColor provides colors.textMuted) {
                Markdown(block.blocks, Modifier.padding(start = 12.dp))
            }
        }
        is MdBlock.ItemList -> Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            block.items.forEachIndexed { i, item ->
                Row {
                    val marker = when {
                        item.checked == true -> "☑"
                        item.checked == false -> "☐"
                        block.ordered -> "${block.start + i.toULong()}."
                        else -> "•"
                    }
                    Text(
                        marker,
                        style = type.bodyLarge,
                        color = colors.textFaint,
                        textAlign = TextAlign.End,
                        modifier = Modifier.widthIn(min = 20.dp).padding(end = 8.dp),
                    )
                    Markdown(item.blocks, Modifier.weight(1f))
                }
            }
        }
        is MdBlock.Table -> Table(block)
        MdBlock.Rule -> HorizontalDivider(color = colors.border)
        is MdBlock.Details -> Details(block)
    }
}

/** An HTML `<details>`: its summary on a row that folds the rest away, folded unless it said `open`. */
@Composable
private fun Details(block: MdBlock.Details) {
    val colors = HalTheme.colors
    val type = MaterialTheme.typography
    // Kept across recomposition and scrolling away; a different summary starts afresh.
    val summaryKey = remember(block.summary) { block.summary.joinToString("") { it.text } }
    var open by rememberSaveable(summaryKey) { mutableStateOf(block.open) }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(
            Modifier
                .fillMaxWidth()
                .heightIn(min = 44.dp)
                .clip(HalTheme.shapes.item)
                .clickable { open = !open }
                .padding(end = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(
                if (open) Icons.Outlined.KeyboardArrowDown else Icons.AutoMirrored.Outlined.KeyboardArrowRight,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
                tint = colors.textFaint,
            )
            Box(Modifier.weight(1f)) {
                if (block.summary.isEmpty()) {
                    Text(stringResource(R.string.md_details), style = type.bodyLarge)
                } else {
                    RichText(block.summary, type.bodyLarge)
                }
            }
        }
        if (open) Markdown(block.blocks, Modifier.padding(start = 24.dp))
    }
}

@Composable
private fun RichText(spans: List<MdSpan>, style: TextStyle) {
    if (spans.any { it.picture != null }) {
        PictureText(spans, style)
        return
    }
    val colors = HalTheme.colors
    val codeBackground = colors.surfaceRaised.compositeOver(colors.appBg)
    val codeColor = colors.accentHover
    val link = colors.info
    val gallery = LocalGallery.current
    val pluginAction = LocalPluginAction.current
    val text = remember(spans, codeBackground, codeColor, link, gallery, pluginAction) {
        annotate(
            spans = spans,
            codeBackground = codeBackground,
            codeColor = codeColor,
            linkColor = link,
            onImage = { ref -> gallery?.open(ref) },
            onAction = pluginAction,
        )
    }
    Text(text, style = style, color = LocalContentColor.current)
}

private const val INLINE_PICTURE_MAX_PX = 512
private const val BLOCK_PICTURE_FALLBACK_MAX_PX = 2048
private const val MAX_PICTURE_SIZE_CACHE_ENTRIES = 256

/** Bounded LRU cache of measured markdown picture sizes (in dp) keyed by `HalImageFetcher.diskKey`. */
private val pictureSizeCache = object : LinkedHashMap<String, Pair<Float, Float>>(32, 0.75f, true) {
    override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, Pair<Float, Float>>?): Boolean =
        size > MAX_PICTURE_SIZE_CACHE_ENTRIES
}

private fun cachedPictureSize(key: String): Pair<Float, Float>? =
    synchronized(pictureSizeCache) { pictureSizeCache[key] }

private fun rememberPictureSize(key: String, sizeDp: Pair<Float, Float>) {
    synchronized(pictureSizeCache) { pictureSizeCache[key] = sizeDp }
}

/**
 * A run of text with web pictures (see [MdPicture]). On a line of their own they're drawn at their
 * size (or the one the HTML gave), no wider than the line; among text, as tall as the text. Until one
 * has loaded, or if it can't, its alt text shows.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PictureText(
    spans: List<MdSpan>,
    style: TextStyle,
    modifier: Modifier = Modifier,
    color: Color = LocalContentColor.current,
    textAlign: TextAlign = TextAlign.Unspecified,
) {
    val colors = HalTheme.colors
    val hostId = LocalHostId.current
    val context = LocalContext.current
    val density = LocalDensity.current
    val windowWidthPx = LocalWindowInfo.current.containerSize.width.toFloat()
    val gallery = LocalGallery.current
    val pluginAction = LocalPluginAction.current
    val uriHandler = LocalUriHandler.current

    val isBlockPictures = remember(spans) { spans.all { it.picture != null || it.text.isBlank() } }
    val maxPx = remember(isBlockPictures, windowWidthPx) {
        if (isBlockPictures) {
            thumbnailPx(windowWidthPx.coerceAtLeast(1f)) ?: BLOCK_PICTURE_FALLBACK_MAX_PX
        } else {
            INLINE_PICTURE_MAX_PX
        }
    }

    // Each loaded picture's size in dp, by ref (looked up alongside the bounded LRU cache).
    val sizes = remember(hostId, maxPx) { mutableStateMapOf<String, Pair<Float, Float>>() }
    val failed = remember(hostId, maxPx) { mutableStateMapOf<String, Boolean>() }
    val open: (MdSpan) -> Unit = { span ->
        val action = span.action
        val link = span.link?.takeIf { it.startsWith("https://", true) || it.startsWith("http://", true) }
        val ref = span.picture?.image
        when {
            action != null && pluginAction != null -> pluginAction(action)
            link != null -> { val _ = runCatching { uriHandler.openUri(link) } }
            ref != null -> gallery?.open(ref)
        }
    }
    val loaded: (MdSpan) -> Pair<Float, Float>? = { span ->
        val pic = span.picture
        val ref = pic?.image
        val declaredW = pic?.width
        val declaredH = pic?.height
        when {
            ref == null || failed[ref] == true -> null
            sizes[ref] != null -> sizes[ref]
            declaredW != null && declaredH != null -> declaredW to declaredH
            else -> cachedPictureSize(HalImageFetcher.diskKey(HalImage(ref, hostId, maxPx)))
        }
    }
    if (isBlockPictures) {
        // Pictures on a line of their own: a screenshot, a row of badges.
        // Capture intrinsic dimensions from AsyncImage's onSuccess callback instead of a separate decode.
        FlowRow(
            modifier,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            for (span in spans) {
                val picture = span.picture ?: continue
                val ref = picture.image ?: continue
                val model = remember(ref, hostId, maxPx) { HalImage(ref, hostId, maxPx) }
                val request = remember(context, model, maxPx) {
                    ImageRequest.Builder(context).data(model).size(maxPx).build()
                }
                val size = loaded(span)
                if (size == null) {
                    Box {
                        if (span.text.isNotEmpty()) {
                            Text(span.text, style = style, color = colors.textFaint, modifier = Modifier.clickable { open(span) })
                        }
                        if (failed[ref] != true) {
                            AsyncImage(
                                model = request,
                                contentDescription = null,
                                onSuccess = { success ->
                                    val img = success.result.image
                                    if (img.width > 0 && img.height > 0) {
                                        val scale = HalImageFetcher.scale(model)
                                        val dims = img.width / scale to img.height / scale
                                        rememberPictureSize(HalImageFetcher.diskKey(model), dims)
                                        sizes[ref] = dims
                                    }
                                },
                                onError = { failed[ref] = true },
                                modifier = Modifier.size(1.dp),
                            )
                        }
                    }
                } else {
                    val (width, ratio) = blockSize(picture, size)
                    AsyncImage(
                        model = request,
                        contentDescription = span.text.ifEmpty { null },
                        onError = { failed[ref] = true },
                        modifier = Modifier.width(width).aspectRatio(ratio).clickable { open(span) },
                    )
                }
            }
        }
        return
    }
    // Inline pictures need their aspect ratio for InlineTextContent's Placeholder before Text composes them;
    // fetch only uncached refs without declared HTML dimensions, bounded to INLINE_PICTURE_MAX_PX.
    val unmeasuredInlineRefs = remember(spans, hostId, maxPx) {
        spans.mapNotNull { span ->
            val pic = span.picture ?: return@mapNotNull null
            val ref = pic.image ?: return@mapNotNull null
            if (pic.width != null && pic.height != null) return@mapNotNull null
            if (cachedPictureSize(HalImageFetcher.diskKey(HalImage(ref, hostId, maxPx))) != null) return@mapNotNull null
            ref
        }.distinct()
    }
    LaunchedEffect(unmeasuredInlineRefs, hostId, maxPx) {
        if (unmeasuredInlineRefs.isEmpty()) return@LaunchedEffect
        val loader = SingletonImageLoader.get(context)
        for (ref in unmeasuredInlineRefs) {
            if (ref in sizes) continue
            launch {
                val model = HalImage(ref, hostId, maxPx)
                val cacheKey = HalImageFetcher.diskKey(model)
                val cached = cachedPictureSize(cacheKey)
                if (cached != null) {
                    sizes[ref] = cached
                    return@launch
                }
                val request = ImageRequest.Builder(context).data(model).size(maxPx).build()
                val image = (loader.execute(request) as? SuccessResult)?.image
                if (image != null && image.width > 0 && image.height > 0) {
                    val scale = HalImageFetcher.scale(model)
                    val dims = image.width / scale to image.height / scale
                    rememberPictureSize(cacheKey, dims)
                    sizes[ref] = dims
                }
            }
        }
    }
    val codeBackground = colors.surfaceRaised.compositeOver(colors.appBg)
    val codeColor = colors.accentHover
    val link = colors.info
    val inline = HashMap<String, InlineTextContent>()
    spans.forEachIndexed { i, span ->
        val picture = span.picture ?: return@forEachIndexed
        val ref = picture.image ?: return@forEachIndexed
        val size = loaded(span) ?: return@forEachIndexed
        val ratio = size.first / size.second
        // As tall as the text, or as wide as the HTML says (in dp, here as sp).
        val placeholder = picture.width?.let { w ->
            val width = with(density) { w.dp.toSp() }
            val height = picture.height?.let { with(density) { it.dp.toSp() } } ?: (width.value / ratio).sp
            Placeholder(width, height, PlaceholderVerticalAlign.TextCenter)
        } ?: Placeholder((1.2f * ratio.coerceAtMost(12f)).em, 1.2.em, PlaceholderVerticalAlign.TextCenter)
        val model = HalImage(ref, hostId, maxPx)
        inline["picture:$i"] = InlineTextContent(placeholder) {
            val request = remember(context, model, maxPx) {
                ImageRequest.Builder(context).data(model).size(maxPx).build()
            }
            AsyncImage(
                model = request,
                contentDescription = span.text.ifEmpty { null },
                onError = { failed[ref] = true },
                modifier = Modifier.fillMaxSize().clickable { open(span) },
            )
        }
    }
    val text = remember(spans, inline.keys.toSet(), codeBackground, codeColor, link, gallery, pluginAction) {
        annotate(
            spans = spans,
            codeBackground = codeBackground,
            codeColor = codeColor,
            linkColor = link,
            onImage = { ref -> gallery?.open(ref) },
            onAction = pluginAction,
            pictureId = { i -> "picture:$i".takeIf { it in inline } },
        )
    }
    Text(text, modifier, style = style, color = color, textAlign = textAlign, inlineContent = inline)
}

/** A picture on a line of its own: its width (as the HTML gives it, or its own) and its aspect ratio. */
private fun blockSize(picture: MdPicture, loaded: Pair<Float, Float>): Pair<Dp, Float> {
    val (width, height) = loaded
    val (declaredWidth, declaredHeight) = picture.width to picture.height
    val ratio = if (declaredWidth != null && declaredHeight != null) declaredWidth / declaredHeight else width / height
    return (declaredWidth ?: declaredHeight?.let { it * ratio } ?: width).dp to ratio
}

private fun annotate(
    spans: List<MdSpan>,
    codeBackground: Color,
    codeColor: Color,
    linkColor: Color,
    onImage: (String) -> Unit,
    onAction: ((String) -> Unit)? = null,
    // The inline content drawing span `i`'s picture, if it has loaded; else its alt text shows.
    pictureId: (Int) -> String? = { null },
): AnnotatedString =
    buildAnnotatedString {
        spans.forEachIndexed { i, span ->
            val id = pictureId(i)
            if (id != null) {
                appendInlineContent(id, span.text.ifEmpty { " " })
                return@forEachIndexed
            }
            val style = SpanStyle(
                fontSize = if (span.small) 0.8.em else TextUnit.Unspecified,
                fontWeight = if (span.bold) FontWeight.SemiBold else null,
                fontStyle = if (span.italic) FontStyle.Italic else null,
                textDecoration = if (span.strike) TextDecoration.LineThrough else null,
                fontFamily = if (span.code) CodeFont else null,
                color = if (span.code) codeColor else Color.Unspecified,
                background = if (span.code) codeBackground else Color.Unspecified,
            )
            // The core only passes web links; check again before making one tappable.
            val url = span.link?.takeIf { it.startsWith("https://", true) || it.startsWith("http://", true) }
            val linkStyle = TextLinkStyles(
                SpanStyle(color = linkColor, textDecoration = TextDecoration.Underline),
            )
            val image = span.image
            val action = span.action
            if (image != null) {
                // A picture on the Mac: opens in the thread's viewer.
                val open = LinkAnnotation.Clickable("image:$image", linkStyle) { onImage(image) }
                withLink(open) { withStyle(style) { append(span.text) } }
            } else if (action != null && onAction != null) {
                val fire = LinkAnnotation.Clickable("action:$action", linkStyle) { onAction(action) }
                withLink(fire) { withStyle(style) { append(span.text) } }
            } else if (url != null) {
                withLink(LinkAnnotation.Url(url, linkStyle)) { withStyle(style) { append(span.text) } }
            } else {
                withStyle(style) { append(span.text) }
            }
        }
    }

/**
 * Code and tool output: monospace, bordered, with language header and Copy button.
 * Lines scroll sideways, or with [wrap] wrap and stop at [maxLines] (Copy still takes it all).
 */
@Composable
fun CodeBlock(
    code: String,
    modifier: Modifier = Modifier,
    label: String? = null,
    error: Boolean = false,
    wrap: Boolean = false,
    maxLines: Int = Int.MAX_VALUE,
    footnote: String? = null,
) {
    val colors = HalTheme.colors
    val context = LocalContext.current
    val view = LocalView.current
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1500)
            copied = false
        }
    }
    val borderColor = if (error) colors.danger.copy(alpha = 0.35f) else colors.border
    val headerLabel = label?.takeIf { it.isNotBlank() } ?: stringResource(R.string.code_plain)
    val diff = !error && label.equals("diff", ignoreCase = true)
    val shown = remember(code, diff, colors) {
        if (diff) diffText(code, added = colors.diffAddText, removed = colors.diffDelText) else AnnotatedString(code)
    }
    Surface(
        color = colors.codeBg,
        contentColor = if (error) colors.danger else colors.text,
        shape = HalTheme.shapes.card,
        border = BorderStroke(1.dp, borderColor),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column {
            Row(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp)
                    .padding(start = 12.dp, end = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    headerLabel,
                    style = MaterialTheme.typography.labelSmall,
                    color = if (error) colors.danger else colors.textMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Row(
                    Modifier
                        .heightIn(min = 44.dp)
                        .clip(HalTheme.shapes.item)
                        .clickable {
                            HalHaptics.confirm(view)
                            val clip = context.getSystemService(ClipboardManager::class.java)
                            clip?.setPrimaryClip(ClipData.newPlainText(headerLabel, code))
                            // Android 13+ shows its own system clipboard confirmation toast.
                            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                                copied = true
                            }
                        }
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        if (copied) Icons.Outlined.Check else Icons.Outlined.ContentCopy,
                        contentDescription = null,
                        modifier = Modifier.size(15.dp),
                        tint = if (copied) colors.success else colors.textMuted,
                    )
                    Text(
                        stringResource(if (copied) R.string.action_copied else R.string.action_copy),
                        style = MaterialTheme.typography.labelSmall,
                        color = if (copied) colors.success else colors.textMuted,
                    )
                }
            }
            HorizontalDivider(color = borderColor)
            Text(
                shown,
                style = MaterialTheme.typography.bodySmall.copy(
                    fontFamily = CodeFont,
                    lineHeight = 22.sp,
                ),
                color = if (error) colors.danger else colors.text,
                softWrap = wrap,
                maxLines = maxLines,
                // Compose lays out unwrapped text with an ellipsis as one line,
                // which hid every line but the first: unwrapped lines scroll instead.
                overflow = if (wrap) TextOverflow.Ellipsis else TextOverflow.Clip,
                modifier = Modifier
                    .fillMaxWidth()
                    .then(if (wrap) Modifier else Modifier.horizontalScroll(rememberScrollState()))
                    .padding(horizontal = 12.dp, vertical = 10.dp),
            )
            if (!footnote.isNullOrBlank()) {
                HorizontalDivider(color = borderColor)
                Text(
                    footnote,
                    style = MaterialTheme.typography.labelSmall,
                    color = colors.textMuted,
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                )
            }
        }
    }
}

/** How a line of a diff is drawn. */
enum class DiffLine { Added, Removed, Other }

/** A `+` line is added and a `-` line removed; the `+++ ` and `--- ` file headers are neither, as on the Mac. */
fun diffLine(line: String): DiffLine = when {
    line.startsWith("+++ ") || line.startsWith("--- ") -> DiffLine.Other
    line.startsWith("+") -> DiffLine.Added
    line.startsWith("-") -> DiffLine.Removed
    else -> DiffLine.Other
}

/** A diff's text with its added lines in [added] and its removed lines in [removed]. */
private fun diffText(code: String, added: Color, removed: Color): AnnotatedString = buildAnnotatedString {
    code.split('\n').forEachIndexed { i, line ->
        if (i > 0) append('\n')
        when (diffLine(line)) {
            DiffLine.Added -> withStyle(SpanStyle(color = added)) { append(line) }
            DiffLine.Removed -> withStyle(SpanStyle(color = removed)) { append(line) }
            DiffLine.Other -> append(line)
        }
    }
}

/** A table whose columns are as wide as their widest cell (within limits). */
@Composable
private fun Table(table: MdBlock.Table) {
    val colors = HalTheme.colors
    val headerBg = colors.surfaceRaised.compositeOver(colors.appBg)
    val oddRowBg = colors.text.copy(alpha = 0.035f).compositeOver(colors.appBg)
    val evenRowBg = colors.appBg
    val codeBackground = headerBg
    val codeColor = colors.accentHover
    val linkColor = colors.info
    val gallery = LocalGallery.current
    val pluginAction = LocalPluginAction.current
    val rows = remember(table) { listOf(table.header) + table.rows.map { it.cells } }
    val columns = rows.maxOf { it.size }
    if (columns == 0) return
    val shape = HalTheme.shapes.card
    val scroll = rememberScrollState()
    val fade = colors.appBg
    Box(
        Modifier
            .clip(shape)
            .border(1.dp, colors.border, shape),
    ) {
        Layout(
            content = {
                rows.forEachIndexed { r, cells ->
                    val cellBg = when {
                        r == 0 -> headerBg
                        r % 2 == 0 -> oddRowBg
                        else -> evenRowBg
                    }
                    for (c in 0 until columns) {
                        val cell = cells.getOrNull(c)
                        val align = when (table.alignments.getOrNull(c)) {
                            MdAlign.CENTER -> TextAlign.Center
                            MdAlign.RIGHT -> TextAlign.End
                            else -> TextAlign.Start
                        }
                        val style = if (r == 0) MaterialTheme.typography.labelLarge else MaterialTheme.typography.bodyMedium
                        val cellModifier = Modifier.background(cellBg).padding(horizontal = 10.dp, vertical = 6.dp)
                        if (cell != null && cell.spans.any { it.picture != null }) {
                            // Badges (Renovate's age and confidence), usually linked.
                            PictureText(cell.spans, style, cellModifier, colors.text, align)
                            continue
                        }
                        val text = remember(cell, codeBackground, codeColor, linkColor, gallery, pluginAction) {
                            annotate(
                                spans = cell?.spans.orEmpty(),
                                codeBackground = codeBackground,
                                codeColor = codeColor,
                                linkColor = linkColor,
                                onImage = { ref -> gallery?.open(ref) },
                                onAction = pluginAction,
                            )
                        }
                        Text(
                            text,
                            style = style,
                            color = colors.text,
                            textAlign = align,
                            modifier = cellModifier,
                        )
                    }
                }
            },
            // The 1dp gap between rows shows through as horizontal separators.
            modifier = Modifier.horizontalScroll(scroll).background(colors.border),
        ) { measurables, _ ->
            val min = 72.dp.roundToPx()
            val max = 240.dp.roundToPx()
            val widths = IntArray(columns)
            measurables.forEachIndexed { i, m ->
                val c = i % columns
                widths[c] = maxOf(widths[c], m.maxIntrinsicWidth(Constraints.Infinity).coerceIn(min, max))
            }
            val heights = measurables.chunked(columns).map { row ->
                row.withIndex().maxOf { (c, m) -> m.minIntrinsicHeight(widths[c]) }
            }
            val placeables = measurables.mapIndexed { i, m ->
                m.measure(Constraints.fixed(widths[i % columns], heights[i / columns]))
            }
            val line = 1.dp.roundToPx()
            val width = widths.sum()
            val height = heights.sum() + line * (heights.size - 1).coerceAtLeast(0)
            layout(width, height) {
                var y = 0
                placeables.chunked(columns).forEachIndexed { r, row ->
                    var x = 0
                    row.forEachIndexed { c, p ->
                        p.placeRelative(x, y)
                        x += widths[c]
                    }
                    y += heights[r] + line
                }
            }
        }
        // A wide table scrolls sideways; the fade says there's more to the right.
        if (scroll.canScrollForward) {
            Spacer(
                Modifier
                    .matchParentSize()
                    .drawWithCache {
                        val w = 28.dp.toPx().coerceAtMost(size.width)
                        val brush = Brush.horizontalGradient(
                            listOf(Color.Transparent, fade),
                            startX = size.width - w,
                            endX = size.width,
                        )
                        val topLeft = Offset(size.width - w, 0f)
                        val rectSize = Size(w, size.height)
                        onDrawBehind {
                            drawRect(brush, topLeft = topLeft, size = rectSize)
                        }
                    },
            )
        }
    }
}
