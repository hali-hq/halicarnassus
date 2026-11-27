package com.halicarnassus.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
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
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import com.halicarnassus.core.MdAlign
import com.halicarnassus.core.MdBlock
import com.halicarnassus.core.MdSpan

/** Markdown the core parsed, drawn with Compose's own text. */
@Composable
fun Markdown(blocks: List<MdBlock>, modifier: Modifier = Modifier) {
    Column(modifier, verticalArrangement = Arrangement.spacedBy(10.dp)) {
        blocks.forEach { MarkdownBlock(it) }
    }
}

@Composable
private fun MarkdownBlock(block: MdBlock) {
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
        is MdBlock.Code -> CodeBlock(block.code, label = block.language)
        is MdBlock.Quote -> Row(Modifier.height(IntrinsicSize.Min)) {
            Box(
                Modifier.width(3.dp).fillMaxHeight().clip(RoundedCornerShape(2.dp))
                    .background(MaterialTheme.colorScheme.outlineVariant),
            )
            Markdown(block.blocks, Modifier.padding(start = 12.dp))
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
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        textAlign = TextAlign.End,
                        modifier = Modifier.widthIn(min = 20.dp).padding(end = 8.dp),
                    )
                    Markdown(item.blocks, Modifier.weight(1f))
                }
            }
        }
        is MdBlock.Table -> Table(block)
        MdBlock.Rule -> HorizontalDivider()
    }
}

@Composable
private fun RichText(spans: List<MdSpan>, style: TextStyle) {
    val codeBackground = MaterialTheme.colorScheme.surfaceContainerHighest
    val link = MaterialTheme.colorScheme.primary
    val text = remember(spans, codeBackground, link) { annotate(spans, codeBackground, link) }
    Text(text, style = style)
}

private fun annotate(spans: List<MdSpan>, codeBackground: Color, linkColor: Color): AnnotatedString =
    buildAnnotatedString {
        for (span in spans) {
            val style = SpanStyle(
                fontWeight = if (span.bold) FontWeight.SemiBold else null,
                fontStyle = if (span.italic) FontStyle.Italic else null,
                textDecoration = if (span.strike) TextDecoration.LineThrough else null,
                fontFamily = if (span.code) CodeFont else null,
                background = if (span.code) codeBackground else Color.Unspecified,
            )
            // The core only passes web links; check again before making one tappable.
            val url = span.link?.takeIf { it.startsWith("https://", true) || it.startsWith("http://", true) }
            if (url != null) {
                val linkStyle = TextLinkStyles(
                    SpanStyle(color = linkColor, textDecoration = TextDecoration.Underline),
                )
                withLink(LinkAnnotation.Url(url, linkStyle)) { withStyle(style) { append(span.text) } }
            } else {
                withStyle(style) { append(span.text) }
            }
        }
    }

/** Code and tool output: monospace, scrolling sideways rather than wrapping. */
@Composable
fun CodeBlock(code: String, modifier: Modifier = Modifier, label: String? = null, error: Boolean = false) {
    Surface(
        color = if (error) MaterialTheme.colorScheme.errorContainer else MaterialTheme.colorScheme.surfaceContainerHighest,
        contentColor = if (error) MaterialTheme.colorScheme.onErrorContainer else MaterialTheme.colorScheme.onSurface,
        shape = RoundedCornerShape(12.dp),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 10.dp)) {
            if (!label.isNullOrBlank()) {
                Text(
                    label,
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(bottom = 4.dp),
                )
            }
            Text(
                code,
                style = MaterialTheme.typography.bodySmall.copy(fontFamily = CodeFont),
                softWrap = false,
                modifier = Modifier.horizontalScroll(rememberScrollState()),
            )
        }
    }
}

/** A table whose columns are as wide as their widest cell (within limits). */
@Composable
private fun Table(table: MdBlock.Table) {
    val cellColor = MaterialTheme.colorScheme.surfaceContainerLow
    val rows = remember(table) { listOf(table.header) + table.rows.map { it.cells } }
    val columns = rows.maxOf { it.size }
    if (columns == 0) return
    Box(Modifier.clip(RoundedCornerShape(8.dp)).horizontalScroll(rememberScrollState())) {
        Layout(
            content = {
                rows.forEachIndexed { r, cells ->
                    for (c in 0 until columns) {
                        val cell = cells.getOrNull(c)
                        val align = when (table.alignments.getOrNull(c)) {
                            MdAlign.CENTER -> TextAlign.Center
                            MdAlign.RIGHT -> TextAlign.End
                            else -> TextAlign.Start
                        }
                        val style = if (r == 0) MaterialTheme.typography.labelLarge else MaterialTheme.typography.bodyMedium
                        val text = remember(cell) {
                            annotate(cell?.spans.orEmpty(), Color.Unspecified, Color.Unspecified)
                        }
                        Text(
                            text,
                            style = style,
                            textAlign = align,
                            modifier = Modifier.background(cellColor).padding(horizontal = 10.dp, vertical = 6.dp),
                        )
                    }
                }
            },
            // The gaps between rows show through as lines.
            modifier = Modifier.background(MaterialTheme.colorScheme.outlineVariant),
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
