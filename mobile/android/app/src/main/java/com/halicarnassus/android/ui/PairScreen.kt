package com.halicarnassus.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.TextFieldLineLimits
import android.content.ClipboardManager
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.clearText
import com.halicarnassus.core.PairingInfo
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ContentPaste
import androidx.compose.material.icons.outlined.QrCodeScanner
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import androidx.activity.compose.BackHandler
import com.halicarnassus.android.BuildConfig
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Hub
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.parsePairingLink
import kotlinx.coroutines.launch

/**
 * Pairing: scan the QR code the Mac's Settings show with the app's own
 * scanner, or paste its text. Nothing outside the app can start a pairing.
 */
@Composable
fun PairScreen(hub: Hub) {
    val pairingWith by hub.pairingWith.collectAsStateWithLifecycle()
    val pairing by hub.pairing.collectAsStateWithLifecycle()
    val connection by hub.connection.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    // Not saved with the activity's state: it holds the pairing code.
    val link = remember { TextFieldState() }
    val pairPasted = { info: PairingInfo ->
        // The code is spent once used: if it came from the clipboard (the
        // paste button or a long-press paste), don't leave it there.
        val clipboard = context.getSystemService(ClipboardManager::class.java)
        val clip = clipboard?.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(context)
        if (clip != null && clip.toString().trim() == link.text.toString().trim()) clipboard.clearPrimaryClip()
        // The code is spent once tried: don't leave it to be tried again.
        link.clearText()
        hub.pair(info)
    }
    var scanError by remember { mutableStateOf<String?>(null) }
    // Debug builds also take a test host off the tailnet (the emulator's 10.0.2.2).
    val parsed = remember(link.text) { parsePairingLink(link.text.toString(), BuildConfig.DEBUG) }
    val scanFailed = stringResource(R.string.pair_scan_failed)

    Scaffold { padding ->
        Box(Modifier.fillMaxSize().padding(padding).imePadding(), contentAlignment = Alignment.Center) {
            Column(
                Modifier
                    .widthIn(max = 480.dp)
                    .verticalScroll(rememberScrollState())
                    .padding(24.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(16.dp),
            ) {
                Surface(shape = CircleShape, color = MaterialTheme.colorScheme.primaryContainer, modifier = Modifier.size(96.dp)) {
                    Icon(
                        painterResource(R.drawable.ic_launcher_foreground),
                        contentDescription = null,
                        tint = MaterialTheme.colorScheme.onPrimaryContainer,
                    )
                }
                Text(stringResource(R.string.pair_title), style = MaterialTheme.typography.headlineMedium, textAlign = TextAlign.Center)
                Text(
                    stringResource(R.string.pair_body),
                    style = MaterialTheme.typography.bodyLarge,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.Center,
                )
                val trying = pairingWith
                if (trying != null) {
                    // Leaving while pairing gives it up (the code is spent either way).
                    BackHandler(onBack = hub::cancelPairing)
                    Pairing(trying.host, connection, onConfirm = hub::confirmPairing, onCancel = hub::cancelPairing)
                } else {
                    Button(
                        onClick = {
                            scanError = null
                            val options = GmsBarcodeScannerOptions.Builder()
                                .setBarcodeFormats(Barcode.FORMAT_QR_CODE)
                                .enableAutoZoom()
                                .build()
                            GmsBarcodeScanning.getClient(context, options).startScan()
                                .addOnSuccessListener { code ->
                                    val found = code.rawValue?.let { parsePairingLink(it, BuildConfig.DEBUG) }
                                    if (found != null) hub.pair(found) else scanError = scanFailed
                                }
                                .addOnFailureListener { scanError = it.localizedMessage ?: scanFailed }
                        },
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Icon(Icons.Outlined.QrCodeScanner, null, Modifier.padding(end = 8.dp))
                        Text(stringResource(R.string.pair_scan))
                    }
                    scanError?.let {
                        Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
                    }
                    OutlinedTextField(
                        state = link,
                        label = { Text(stringResource(R.string.pair_paste_label)) },
                        placeholder = { Text("HAL-PAIR-2 …") },
                        lineLimits = TextFieldLineLimits.SingleLine,
                        keyboardOptions = KeyboardOptions(
                            keyboardType = KeyboardType.Ascii,
                            autoCorrectEnabled = false,
                            imeAction = ImeAction.Go,
                        ),
                        onKeyboardAction = { parsed?.let(pairPasted) },
                        isError = link.text.isNotBlank() && parsed == null,
                        supportingText = if (link.text.isNotBlank() && parsed == null) {
                            { Text(stringResource(R.string.pair_not_a_link)) }
                        } else {
                            null
                        },
                        trailingIcon = {
                            IconButton(onClick = {
                                scope.launch {
                                    val text = clipboard.getClipEntry()?.clipData?.takeIf { it.itemCount > 0 }
                                        ?.getItemAt(0)?.coerceToText(context)?.toString()
                                    if (text != null) link.setTextAndPlaceCursorAtEnd(text.trim())
                                }
                            }) { Icon(Icons.Outlined.ContentPaste, stringResource(R.string.action_paste)) }
                        },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    FilledTonalButton(
                        onClick = { parsed?.let(pairPasted) },
                        enabled = parsed != null,
                        modifier = Modifier.fillMaxWidth(),
                    ) { Text(stringResource(R.string.pair_action)) }
                    if (pairing != null) {
                        // Re-pairing from a link while paired: offer the way back.
                        TextButton(onClick = hub::cancelPairing) { Text(stringResource(R.string.action_cancel)) }
                    }
                }
            }
        }
    }
}

@Composable
private fun Pairing(
    host: String,
    connection: ConnectionState,
    onConfirm: (Boolean) -> Unit,
    onCancel: () -> Unit,
) {
    if (connection is ConnectionState.Pairing) {
        ConfirmCode(connection.code, connection.confirmed, onConfirm, onCancel)
        return
    }
    val problem = when (connection) {
        is ConnectionState.Refused -> connection.message
        is ConnectionState.Waiting -> connection.error
        else -> null
    }
    Card(
        colors = if (connection is ConnectionState.Refused) {
            CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.errorContainer)
        } else {
            CardDefaults.cardColors()
        },
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            if (connection !is ConnectionState.Refused) {
                CircularProgressIndicator(Modifier.size(28.dp).align(Alignment.CenterHorizontally))
            }
            Text(
                stringResource(
                    if (connection is ConnectionState.Refused) R.string.pair_refused else R.string.pair_pairing,
                    host.substringAfter("://"),
                ),
                style = MaterialTheme.typography.titleMedium,
            )
            problem?.let { Text(it, style = MaterialTheme.typography.bodyMedium) }
            if (connection is ConnectionState.Refused && problem?.contains("new code") != true) {
                Text(stringResource(R.string.pair_new_code), style = MaterialTheme.typography.bodyMedium)
            }
            TextButton(onClick = onCancel, modifier = Modifier.align(Alignment.End)) {
                Text(stringResource(if (connection is ConnectionState.Refused) R.string.pair_scan_new else R.string.action_cancel))
            }
        }
    }
}

/**
 * Numeric comparison: the user checks the Mac shows the same digits and says
 * so here (the phone takes the Mac's welcome only then) and clicks Allow there.
 */
@Composable
private fun ConfirmCode(code: String, confirmed: Boolean, onConfirm: (Boolean) -> Unit, onCancel: () -> Unit) {
    Card(modifier = Modifier.fillMaxWidth()) {
        Column(
            Modifier.padding(20.dp).fillMaxWidth(),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(stringResource(R.string.pair_confirm_title), style = MaterialTheme.typography.titleMedium)
            Text(
                code,
                style = MaterialTheme.typography.displayMedium.copy(fontFamily = CodeFont),
                color = MaterialTheme.colorScheme.primary,
                modifier = Modifier.semantics { contentDescription = code.toList().joinToString(" ") },
            )
            Text(
                stringResource(if (confirmed) R.string.pair_confirm_waiting else R.string.pair_confirm_body),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
            )
            if (confirmed) {
                CircularProgressIndicator(Modifier.size(24.dp), strokeWidth = 2.dp)
                TextButton(onClick = onCancel, modifier = Modifier.align(Alignment.End)) {
                    Text(stringResource(R.string.action_cancel))
                }
            } else {
                Button(onClick = { onConfirm(true) }, modifier = Modifier.fillMaxWidth()) {
                    Text(stringResource(R.string.pair_codes_match))
                }
                OutlinedButton(onClick = { onConfirm(false) }, modifier = Modifier.fillMaxWidth()) {
                    Text(stringResource(R.string.pair_codes_differ))
                }
            }
        }
    }
}
