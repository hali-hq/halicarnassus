package com.halicarnassus.android

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import com.halicarnassus.android.ui.HalAppUi
import com.halicarnassus.android.ui.HalTheme

/**
 * The one activity. It takes no links from outside: a pairing code comes
 * only from the in-app scanner or a paste, so no other app or web page can
 * push one in.
 */
class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val hub = (application as HalApp).hub
        setContent { HalTheme { HalAppUi(hub) } }
    }
}
