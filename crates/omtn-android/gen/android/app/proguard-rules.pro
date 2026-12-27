# Add project specific ProGuard rules here.
# You can control the set of applied configuration files using the
# proguardFiles setting in build.gradle.
#
# For more details, see
#   http://developer.android.com/guide/developing/tools/proguard.html

# If your project uses WebView with JS, uncomment the following
# and specify the fully qualified class name to the JavaScript interface
# class:
#-keepclassmembers class fqcn.of.javascript.interface.for.webview {
#   public *;
#}

# Uncomment this to preserve the line number information for
# debugging stack traces.
#-keepattributes SourceFile,LineNumberTable

# If you keep the line number information, uncomment this to
# hide the original source file name.
#-renamesourcefileattribute SourceFile

# Keep the Storage class — it is reached only via JNI from libomtn_android.so,
# so R8 has no way to see it as live and would otherwise strip Storage.init /
# Storage.setSecret / Storage.getSecret / Storage.removeSecret, causing
# `java.lang.NoSuchMethodError` on first launch of release builds.
-keep class com.ohmyterm.mobile.Storage { *; }

# Same story: the APK download pipeline reaches DownloadsSink only via JNI
# from libomtn_android.so — without a keep rule R8 strips open/write/close
# and every download dies with NoSuchMethodError on release builds.
-keep class com.ohmyterm.mobile.DownloadsSink { *; }

# Same story (issue #229's bridge, learned the hard way on Play 4.3.17):
# billing.rs reaches Billing only via JNI (init/purchaseBlocking/productsBlocking/
# snapshot/refreshBlocking…), so R8 strips/shrinks them on the play variant and
# `billing bridge init failed: Method not found: init` kills every billing
# command — omta then reports "in-app purchase unavailable" on release builds.
-keep class com.ohmyterm.mobile.Billing { *; }

# Rust dispatches optional theme and embedded Page Session calls by JNI method name.
-keepclassmembers class com.ohmyterm.mobile.MainActivity {
  public void applyOmtnTheme(boolean, int, int, int);
  public void pageSessionOpen(java.lang.String, java.lang.String, java.lang.String, double, double, double, double, boolean, boolean, boolean);
  public void pageSessionSetBounds(java.lang.String, double, double, double, double, boolean, boolean);
  public void pageSessionNavigate(java.lang.String, java.lang.String);
  public void pageSessionReload(java.lang.String);
  public void pageSessionHistory(java.lang.String, java.lang.String);
  public void pageSessionEval(java.lang.String, java.lang.String);
  public void pageSessionSetPersistScripts(java.lang.String, java.lang.String);
  public void pageSessionClose(java.lang.String);
  public void pageSessionCloseAll();
}

# Embedded Page Session host class & JS bridge (reached via MainActivity JNI + WebView JS).
-keep class com.ohmyterm.mobile.PageSessionHost { *; }
-keep class com.ohmyterm.mobile.PageSessionHost$* { *; }

# Peer transfer (gitea #19): reached only via JNI from libomtn_android.so —
# copyToCache (picked file → app cache) and setMulticastEnabled (the Wi-Fi
# MulticastLock around mDNS browsing). R8 has no call-graph edge from Rust and
# strips both on release builds without this rule.
-keep class com.ohmyterm.mobile.PeerSource { *; }

# Keep the Kotlin-generated accessor that Tauri's Rust/JNI side calls during
# Android WebView startup. If R8 strips this getter, release builds crash with
# `NoSuchMethodError: getPluginManager()`.
-keep class com.ohmyterm.mobile.TauriActivity {
  public app.tauri.plugin.PluginManager getPluginManager();
}

# Tink (pulled in transitively by androidx.security.crypto for
# EncryptedSharedPreferences) references compile-time-only annotations that
# aren't on the runtime classpath. Silence R8 instead of shipping the
# unused annotation jars.
-dontwarn javax.annotation.Nullable
-dontwarn javax.annotation.concurrent.GuardedBy

# --- Generic reflection surfaces -------------------------------------------
# R8 cannot see name-based lookups that happen outside the Java call graph.
# The per-class keeps above are all one kind: Rust -> Kotlin, where native
# code does FindClass/GetMethodID by name (each was a release-only
# NoSuchMethodError before its rule existed). The two rules below cover the
# other kinds wholesale so a new reflective surface stops being one crash
# apiece. Do NOT replace them with a package-wide `-keep class ** {*;}` —
# that would undo obfuscation entirely.

# (a) Java -> Rust: a native method binds to its JNI export by symbol name
#     (Java_pkg_Class_method). Obfuscating the class or method name breaks
#     the binding with UnsatisfiedLinkError at load time.
-keepclasseswithmembernames class * {
    native <methods>;
}

# (b) JS -> Java: WebView pages call addJavascriptInterface objects by
#     method name (omtn insets bridge). AGP's default proguard file already
#     keeps these; restated so the guarantee does not depend on that file.
-keepclassmembers class * {
    @android.webkit.JavascriptInterface <methods>;
}
