# UniFFI's bindings reach the Rust library through JNA, by reflection.
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-keep class com.halicarnassus.core.** { *; }
-dontwarn java.awt.**

# ML Kit's code scanner (and the Firebase component runtime it rides on)
# builds its components by reflection from manifest metadata. R8 full mode
# strips or renames what that needs, and GmsBarcodeScanning.getClient()
# then crashes with an NPE on a real phone (Play services; the emulator has
# none, so only a device shows it). Keep them whole.
-keep class com.google.mlkit.** { *; }
-keep class com.google.android.gms.internal.mlkit_code_scanner.** { *; }
-keep class com.google.android.gms.internal.mlkit_vision_common.** { *; }
-keep class com.google.firebase.components.** { *; }
-keep class * implements com.google.firebase.components.ComponentRegistrar { *; }
