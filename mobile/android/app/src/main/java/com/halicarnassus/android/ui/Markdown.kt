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
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Check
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
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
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
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.halicarnassus.android.R
import com.halicarnassus.core.MdAlign
import com.halicarnassus.core.MdBlock
import com.halicarnassus.core.MdSpan
import kotlinx.coroutines.delay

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
    }
}

@Composable
private fun RichText(spans: List<MdSpan>, style: TextStyle) {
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

private fun annotate(
    spans: List<MdSpan>,
    codeBackground: Color,
    codeColor: Color,
    linkColor: Color,
    onImage: (String) -> Unit,
    onAction: ((String) -> Unit)? = null,
): AnnotatedString =
    buildAnnotatedString {
        for (span in spans) {
            val style = SpanStyle(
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
    Surface(
        color = colors.codeBg,
        contentColor = if (error) colors.danger else colors.text,
        shape = RoundedCornerShape(8.dp),
        border = BorderStroke(1.dp, borderColor),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column {
            Row(
                Modifier
                    .fillMaxWidth()
                    .padding(start = 12.dp, end = 6.dp, top = 4.dp, bottom = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    headerLabel,
                    style = MaterialTheme.typography.labelSmall,
                    color = if (error) colors.danger else colors.textFaint,
                    modifier = Modifier.weight(1f),
                )
                Row(
                    Modifier
                        .clip(RoundedCornerShape(4.dp))
                        .clickable {
                            HalHaptics.confirm(view)
                            val clip = context.getSystemService(ClipboardManager::class.java)
                            clip?.setPrimaryClip(ClipData.newPlainText(headerLabel, code))
                            // Android 13+ shows its own system clipboard confirmation toast.
                            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                                copied = true
                            }
                        }
                        .padding(horizontal = 8.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        if (copied) Icons.Outlined.Check else Icons.Outlined.ContentCopy,
                        contentDescription = null,
                        modifier = Modifier.size(15.dp),
                        tint = if (copied) colors.success else colors.textFaint,
                    )
                    Text(
                        stringResource(if (copied) R.string.action_copied else R.string.action_copy),
                        style = MaterialTheme.typography.labelSmall,
                        color = if (copied) colors.success else colors.textFaint,
                    )
                }
            }
            HorizontalDivider(color = borderColor)
            Text(
                code,
                style = MaterialTheme.typography.bodySmall.copy(
                    fontFamily = CodeFont,
                    lineHeight = 22.sp,
                ),
                color = if (error) colors.danger else colors.text,
                softWrap = wrap,
                maxLines = maxLines,
                overflow = TextOverflow.Ellipsis,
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
                    color = colors.textFaint,
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                )
            }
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
    val shape = RoundedCornerShape(8.dp)
    Box(
        Modifier
            .clip(shape)
            .border(1.dp, colors.border, shape)
            .horizontalScroll(rememberScrollState()),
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
                            modifier = Modifier.background(cellBg).padding(horizontal = 10.dp, vertical = 6.dp),
                        )
                    }
                }
            },
            // The 1dp gap between rows shows through as horizontal separators.
            modifier = Modifier.background(colors.border),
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
    }
}
