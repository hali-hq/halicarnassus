# UniFFI's bindings reach the Rust library through JNA, by reflection.
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-keep class com.halicarnassus.core.** { *; }
-dontwarn java.awt.**
