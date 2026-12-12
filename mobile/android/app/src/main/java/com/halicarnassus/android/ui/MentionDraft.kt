package com.halicarnassus.android.ui

import androidx.compose.ui.text.TextRange
import com.halicarnassus.core.MentionIssue
import com.halicarnassus.core.MessageMention
import com.halicarnassus.core.SentMessage
import java.net.URLDecoder
import java.net.URLEncoder

// Keep the identity inside the editor's atomic replacement. Copying, moving and
// saving the draft then keep each occurrence, even when two titles are equal.
private val token = Regex("\uE000hal:([^\uE000\uE001]+)\uE001")

internal fun encodeMention(target: Mention): String {
    val fields = when (target) {
        is Mention.Thread -> listOf(target.id, target.title, target.project)
        is Mention.Issue -> listOf(target.repo, target.number.toString(), target.title, target.closed.toString(), target.url)
    }
    return fields.joinToString(":", "\uE000hal:", "\uE001") { URLEncoder.encode(it, "UTF-8") }
}

internal fun draftMentions(text: CharSequence): List<MentionSpan> {
    if ('\uE000' !in text) return emptyList()
    return token.findAll(text).mapNotNull { match ->
        val f = try {
            match.groupValues[1].split(':').map { URLDecoder.decode(it, "UTF-8") }
        } catch (_: IllegalArgumentException) {
            return@mapNotNull null
        }
        val target = when (f.size) {
            3 -> Mention.Thread(f[0], f[1], f[2])
            5 -> Mention.Issue(f[0], f[1].toIntOrNull() ?: return@mapNotNull null, f[2], f[3].toBoolean(), f[4])
            else -> return@mapNotNull null
        }
        MentionSpan(TextRange(match.range.first, match.range.last + 1), target)
    }.toList()
}

internal fun MentionIssue.target() = Mention.Issue(repo, number.toInt(), title, closed, url)

// Only visible text goes to the computer. Compose and the core count UTF-16 units.
internal fun draftMessage(raw: String): SentMessage {
    val text = raw.trim()
    val spans = draftMentions(text)
    if (spans.isEmpty()) return SentMessage(text, emptyList())
    val out = StringBuilder()
    var from = 0
    val mentions = spans.map { (range, target) ->
        out.append(text, from, range.start)
        from = range.end
        val start = out.length
        when (target) {
            is Mention.Thread -> {
                out.append("@").append(target.title)
                MessageMention(start, out.length, target.id, null)
            }
            is Mention.Issue -> {
                out.append("#").append(target.number)
                val issue = MentionIssue(target.repo, target.number.toULong(), target.title, target.closed, target.url)
                MessageMention(start, out.length, null, issue)
            }
        }
    }
    return SentMessage(out.append(text, from, text.length).toString(), mentions)
}
