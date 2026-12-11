package com.halicarnassus.android.ui

import android.net.Uri
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import coil3.compose.AsyncImage
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Machine
import com.halicarnassus.core.ClientException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit

/** A picked photo: uploading until it has the Mac's ref. */
data class Attachment(val uri: Uri, val ref: String? = null)

/**
 * Tracks in-flight upload [Job]s by key so removing an attachment immediately cancels its
 * decode/compress/upload, and bounds concurrency via [Semaphore] so batch picks do not spike RAM/CPU.
 */
internal class AttachmentUploadCoordinator<K>(
    private val scope: CoroutineScope,
    maxConcurrent: Int = MAX_CONCURRENT_UPLOADS,
) {
    private val jobs = HashMap<K, Job>()
    private val semaphore = Semaphore(maxConcurrent)

    fun launch(
        key: K,
        block: suspend () -> Unit,
    ): Job {
        val job = scope.launch {
            val self = coroutineContext.job
            try {
                semaphore.withPermit {
                    block()
                }
            } finally {
                synchronized(jobs) { jobs.remove(key, self) }
            }
        }
        synchronized(jobs) {
            if (job.isActive) {
                jobs[key] = job
            }
        }
        return job
    }

    fun cancel(key: K) {
        val job = synchronized(jobs) { jobs.remove(key) }
        job?.cancel()
    }

    fun cancelAll() {
        val active = synchronized(jobs) {
            jobs.values.toList().also { jobs.clear() }
        }
        active.forEach { it.cancel() }
    }

    internal companion object {
        const val MAX_CONCURRENT_UPLOADS = 2
    }
}

/** Photos picked for a message, each uploaded to the Mac as soon as it's picked. */
class Attachments(private val machine: Machine, scope: CoroutineScope, private val onError: (String) -> Unit) {
    val items = mutableStateListOf<Attachment>()
    private val uploads = AttachmentUploadCoordinator<Uri>(scope)

    val uploading: Boolean get() = items.any { it.ref == null }
    val refs: List<String> get() = items.mapNotNull { it.ref }

    fun add(uris: List<Uri>) {
        for (uri in uris) {
            if (items.any { it.uri == uri }) continue
            items += Attachment(uri)
            uploads.launch(uri) {
                try {
                    val ref = machine.uploadPhoto(uri)
                    val at = items.indexOfFirst { it.uri == uri }
                    if (at >= 0) items[at] = Attachment(uri, ref)
                } catch (e: ClientException) {
                    items.removeAll { it.uri == uri }
                    onError(e.message.orEmpty())
                } catch (e: java.io.IOException) {
                    items.removeAll { it.uri == uri }
                    onError(e.message.orEmpty())
                }
            }
        }
    }

    fun remove(attachment: Attachment) {
        uploads.cancel(attachment.uri)
        items.remove(attachment)
    }

    fun take(): List<Attachment> {
        uploads.cancelAll()
        return items.toList().also { items.clear() }
    }

    fun restore(saved: List<Attachment>) {
        uploads.cancelAll()
        items.clear()
        items.addAll(saved)
    }
}

/** Thumbnails of the picked photos, each with a remove button. */
@Composable
fun AttachmentRow(attachments: List<Attachment>, onRemove: (Attachment) -> Unit, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    val shape = HalTheme.shapes.card
    Row(modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        attachments.forEach { attachment ->
            Box(Modifier.size(84.dp)) {
                AsyncImage(
                    model = attachment.uri,
                    contentDescription = null,
                    contentScale = ContentScale.Crop,
                    modifier = Modifier
                        .size(84.dp)
                        .clip(shape)
                        .border(1.dp, colors.border, shape),
                )
                if (attachment.ref == null) {
                    PulsingDot(
                        size = 11.dp,
                        modifier = Modifier.align(Alignment.Center),
                    )
                }
                IconButton(
                    onClick = { onRemove(attachment) },
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .size(32.dp)
                        .padding(2.dp)
                        .clip(HalTheme.shapes.pill)
                        .background(colors.menuBg.copy(alpha = 0.9f)),
                ) {
                    Icon(
                        Icons.Filled.Close,
                        stringResource(R.string.cd_remove_photo),
                        Modifier.size(17.dp),
                        tint = colors.text,
                    )
                }
            }
        }
    }
}
