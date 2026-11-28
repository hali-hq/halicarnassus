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
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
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
import kotlinx.coroutines.launch

/** A picked photo: uploading until it has the Mac's ref. */
data class Attachment(val uri: Uri, val ref: String? = null)

/** Photos picked for a message, each uploaded to the Mac as soon as it's picked. */
class Attachments(private val machine: Machine, private val scope: CoroutineScope, private val onError: (String) -> Unit) {
    val items = mutableStateListOf<Attachment>()

    val uploading: Boolean get() = items.any { it.ref == null }
    val refs: List<String> get() = items.mapNotNull { it.ref }

    fun add(uris: List<Uri>) {
        for (uri in uris) {
            if (items.any { it.uri == uri }) continue
            items += Attachment(uri)
            scope.launch {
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
        items.remove(attachment)
    }

    fun take(): List<Attachment> = items.toList().also { items.clear() }

    fun restore(saved: List<Attachment>) {
        items.clear()
        items.addAll(saved)
    }
}

/** Thumbnails of the picked photos, each with a remove button. */
@Composable
fun AttachmentRow(attachments: List<Attachment>, onRemove: (Attachment) -> Unit, modifier: Modifier = Modifier) {
    val colors = HalTheme.colors
    val shape = RoundedCornerShape(8.dp)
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
                        .clip(CircleShape)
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
