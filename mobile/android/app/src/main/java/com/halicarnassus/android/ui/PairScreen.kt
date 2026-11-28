package com.halicarnassus.android.ui

import android.content.ClipboardManager
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.clearText
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.outlined.ContentPaste
import androidx.compose.material.icons.outlined.Palette
import androidx.compose.material.icons.outlined.QrCodeScanner
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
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
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.error
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import com.halicarnassus.android.BuildConfig
import com.halicarnassus.android.R
import com.halicarnassus.android.data.Hub
import com.halicarnassus.android.data.label
import com.halicarnassus.core.ConnectionState
import com.halicarnassus.core.PairingInfo
import com.halicarnassus.core.parsePairingLink
import kotlinx.coroutines.launch

/**
 * Pairing: scan the QR code the Mac's Settings show with the app's own
 * scanner, or paste its text. Nothing outside the app can start a pairing.
 */
@Composable
fun PairScreen(
    hub: Hub,
    appIcon: HalAppIcon = HalAppIcon.ORIGINAL,
    /** The theme and icon (the first pairing, when there's no Settings yet). */
    onOpenAppearance: (() -> Unit)? = null,
    /** Pairing another Mac: go back to the drawer. Null for the first. */
    onClose: (() -> Unit)? = null,
) {
    val colors = HalTheme.colors
    val pairingWith by hub.pairingWith.collectAsStateWithLifecycle()
    val pairer by hub.pairer.collectAsStateWithLifecycle()
    val connection = pairer?.connection?.collectAsStateWithLifecycle()?.value ?: ConnectionState.NotPaired
    val context = LocalContext.current
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    // Not saved with the activity's state: it holds the pairing code.
    val link = remember { TextFieldState() }
    val pairPasted = { info: PairingInfo ->
        // The code is spent once used: if it came from the clipboard (the
        // paste button or a long-press paste), don't leave it there.
        val clipboardManager = context.getSystemService(ClipboardManager::class.java)
        val clip = clipboardManager?.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(context)
        if (clip != null && clip.toString().trim() == link.text.toString().trim()) clipboardManager.clearPrimaryClip()
        // The code is spent once tried: don't leave it to be tried again.
        link.clearText()
        hub.pair(info)
    }
    var scanError by remember { mutableStateOf<String?>(null) }
    // Debug builds also take a test host off the tailnet (the emulator's 10.0.2.2).
    val parsed = remember(link.text) { parsePairingLink(link.text.toString(), BuildConfig.DEBUG) }
    val scanFailed = stringResource(R.string.pair_scan_failed)

    Box(Modifier.fillMaxSize().halCanvasBackground(colors)) {
        Scaffold(
            containerColor = Color.Transparent,
            contentColor = colors.text,
        ) { padding ->
            Box(Modifier.fillMaxSize().padding(padding).imePadding()) {
                if (onOpenAppearance != null) {
                    IconButton(
                        onClick = onOpenAppearance,
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(8.dp),
                    ) {
                        Icon(
                            Icons.Outlined.Palette,
                            contentDescription = stringResource(R.string.action_appearance),
                            tint = colors.textMuted,
                        )
                    }
                }
                if (onClose != null) {
                    IconButton(
                        onClick = onClose,
                        modifier = Modifier
                            .align(Alignment.TopStart)
                            .padding(8.dp),
                    ) {
                        Icon(
                            Icons.Filled.Close,
                            contentDescription = stringResource(R.string.action_close),
                            tint = colors.textMuted,
                        )
                    }
                }
                Column(
                    Modifier
                        .align(Alignment.Center)
                        .widthIn(max = 480.dp)
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 24.dp, vertical = 32.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    // Warm lit-stone brand mark over a soft sand aura (matching desktop greeting()).
                    Box(contentAlignment = Alignment.Center) {
                        Box(
                            Modifier
                                .size(180.dp)
                                .background(
                                    Brush.radialGradient(
                                        colors = listOf(
                                            colors.accent.copy(alpha = if (colors.isLight) 0.20f else 0.24f),
                                            Color.Transparent,
                                        ),
                                    ),
                                ),
                        )
                        HalAppIconArtwork(
                            icon = appIcon,
                            size = 92.dp,
                            cornerRadius = 22.dp,
                        )
                    }
                    Text(
                        stringResource(if (onClose != null) R.string.add_mac_title else R.string.pair_title),
                        style = MaterialTheme.typography.headlineMedium,
                        color = colors.text,
                        textAlign = TextAlign.Center,
                    )
                    Text(
                        stringResource(if (onClose != null) R.string.add_mac_body else R.string.pair_body),
                        style = MaterialTheme.typography.bodyMedium,
                        color = colors.textMuted,
                        textAlign = TextAlign.Center,
                    )
                    val trying = pairingWith
                    if (trying != null) {
                        // Leaving while pairing gives it up (the code is spent either way).
                        BackHandler(onBack = hub::cancelPairing)
                        Pairing(trying.label(), connection, onConfirm = hub::confirmPairing, onCancel = hub::cancelPairing)
                    } else {
                        val buttonShape = RoundedCornerShape(8.dp)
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
                            shape = buttonShape,
                            colors = ButtonDefaults.buttonColors(
                                containerColor = colors.accent,
                                contentColor = colors.appBg,
                            ),
                            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                        ) {
                            Icon(Icons.Outlined.QrCodeScanner, null, Modifier.padding(end = 8.dp).size(18.dp))
                            Text(stringResource(R.string.pair_scan))
                        }
                        scanError?.let {
                            Text(it, color = colors.danger, style = MaterialTheme.typography.bodySmall)
                        }
                        val isLinkError = link.text.isNotBlank() && parsed == null
                        val pasteLabel = stringResource(R.string.pair_paste_label)
                        val notALinkMsg = stringResource(R.string.pair_not_a_link)
                        val fieldInteraction = remember { MutableInteractionSource() }
                        val fieldFocused by fieldInteraction.collectIsFocusedAsState()
                        val borderColor = when {
                            isLinkError -> colors.danger
                            fieldFocused -> colors.borderStrong
                            else -> colors.border
                        }
                        Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Surface(
                                color = colors.surface,
                                shape = buttonShape,
                                border = BorderStroke(1.dp, borderColor),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Row(
                                    Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(start = 12.dp, end = 4.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    BasicTextField(
                                        state = link,
                                        interactionSource = fieldInteraction,
                                        lineLimits = TextFieldLineLimits.SingleLine,
                                        keyboardOptions = KeyboardOptions(
                                            keyboardType = KeyboardType.Ascii,
                                            autoCorrectEnabled = false,
                                            imeAction = ImeAction.Go,
                                        ),
                                        onKeyboardAction = { parsed?.let(pairPasted) },
                                        textStyle = MaterialTheme.typography.bodyMedium.copy(
                                            color = colors.text,
                                            fontFamily = CodeFont,
                                        ),
                                        cursorBrush = SolidColor(colors.accent),
                                        decorator = { inner ->
                                            Box(
                                                Modifier.fillMaxWidth().padding(vertical = 12.dp),
                                                contentAlignment = Alignment.CenterStart,
                                            ) {
                                                if (link.text.isEmpty()) {
                                                    Text(
                                                        pasteLabel,
                                                        style = MaterialTheme.typography.bodyMedium,
                                                        color = colors.textFaint,
                                                    )
                                                }
                                                inner()
                                            }
                                        },
                                        modifier = Modifier
                                            .weight(1f)
                                            .semantics {
                                                contentDescription = pasteLabel
                                                if (isLinkError) error(notALinkMsg)
                                            },
                                    )
                                    IconButton(onClick = {
                                        scope.launch {
                                            val text = clipboard.getClipEntry()?.clipData?.takeIf { it.itemCount > 0 }
                                                ?.getItemAt(0)?.coerceToText(context)?.toString()
                                            if (text != null) link.setTextAndPlaceCursorAtEnd(text.trim())
                                        }
                                    }) {
                                        Icon(
                                            Icons.Outlined.ContentPaste,
                                            stringResource(R.string.action_paste),
                                            modifier = Modifier.size(18.dp),
                                            tint = colors.textMuted,
                                        )
                                    }
                                }
                            }
                            if (isLinkError) {
                                Text(
                                    stringResource(R.string.pair_not_a_link),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = colors.danger,
                                    modifier = Modifier.padding(horizontal = 4.dp),
                                )
                            }
                        }
                        OutlinedButton(
                            onClick = { parsed?.let(pairPasted) },
                            enabled = parsed != null,
                            shape = buttonShape,
                            border = BorderStroke(1.dp, if (parsed != null) colors.borderStrong else colors.border),
                            colors = ButtonDefaults.outlinedButtonColors(
                                containerColor = if (parsed != null) colors.menuBg else Color.Transparent,
                                contentColor = colors.text,
                                disabledContentColor = colors.textFaint,
                            ),
                            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                        ) { Text(stringResource(R.string.pair_action)) }
                        if (onClose != null) {
                            // Another Mac: the way back to the drawer.
                            TextButton(onClick = onClose) {
                                Text(stringResource(R.string.action_cancel), color = colors.textMuted)
                            }
                        }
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
    val colors = HalTheme.colors
    if (connection is ConnectionState.Pairing) {
        ConfirmCode(connection.code, connection.confirmed, onConfirm, onCancel)
        return
    }
    val refused = connection is ConnectionState.Refused
    val problem = when (connection) {
        is ConnectionState.Refused -> connection.message
        is ConnectionState.Waiting -> connection.error
        else -> null
    }
    Surface(
        color = if (refused) colors.dangerCardBg else colors.surface,
        shape = RoundedCornerShape(12.dp),
        border = BorderStroke(1.dp, if (refused) colors.danger.copy(alpha = 0.35f) else colors.border),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            if (!refused) {
                PulsingDot(size = 10.dp, modifier = Modifier.align(Alignment.CenterHorizontally))
            }
            Text(
                stringResource(
                    if (refused) R.string.pair_refused else R.string.pair_pairing,
                    host.substringAfter("://"),
                ),
                style = MaterialTheme.typography.titleMedium,
                color = colors.text,
            )
            problem?.let {
                Text(it, style = MaterialTheme.typography.bodyMedium, color = colors.textMuted)
            }
            if (refused && problem?.contains("new code") != true) {
                Text(
                    stringResource(R.string.pair_new_code),
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.textMuted,
                )
            }
            TextButton(onClick = onCancel, modifier = Modifier.align(Alignment.End)) {
                Text(
                    stringResource(if (refused) R.string.pair_scan_new else R.string.action_cancel),
                    color = if (refused) colors.danger else colors.textMuted,
                )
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
    val colors = HalTheme.colors
    val buttonShape = RoundedCornerShape(8.dp)
    Surface(
        color = colors.surface,
        shape = RoundedCornerShape(12.dp),
        border = BorderStroke(1.dp, colors.accent.copy(alpha = 0.45f)),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            Modifier.padding(20.dp).fillMaxWidth(),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(
                stringResource(R.string.pair_confirm_title),
                style = MaterialTheme.typography.titleMedium,
                color = colors.text,
            )
            Text(
                code,
                style = MaterialTheme.typography.displayMedium,
                color = colors.text,
                modifier = Modifier.semantics { contentDescription = code.toList().joinToString(" ") },
            )
            Text(
                stringResource(if (confirmed) R.string.pair_confirm_waiting else R.string.pair_confirm_body),
                style = MaterialTheme.typography.bodyMedium,
                color = colors.textMuted,
                textAlign = TextAlign.Center,
            )
            if (confirmed) {
                PulsingDot(size = 10.dp)
                TextButton(onClick = onCancel, modifier = Modifier.align(Alignment.End)) {
                    Text(stringResource(R.string.action_cancel), color = colors.textMuted)
                }
            } else {
                Button(
                    onClick = { onConfirm(true) },
                    shape = buttonShape,
                    colors = ButtonDefaults.buttonColors(
                        containerColor = colors.accent,
                        contentColor = colors.appBg,
                    ),
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                ) {
                    Text(stringResource(R.string.pair_codes_match))
                }
                OutlinedButton(
                    onClick = { onConfirm(false) },
                    shape = buttonShape,
                    border = BorderStroke(1.dp, colors.borderStrong),
                    colors = ButtonDefaults.outlinedButtonColors(
                        containerColor = colors.menuBg,
                        contentColor = colors.text,
                    ),
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                ) {
                    Text(stringResource(R.string.pair_codes_differ))
                }
            }
        }
    }
}
