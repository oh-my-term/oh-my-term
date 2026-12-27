package com.ohmyterm.mobile

import android.app.AlertDialog
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.InputDevice
import android.view.KeyEvent
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebView
import android.webkit.JavascriptInterface
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import kotlin.math.roundToInt

class MainActivity : TauriActivity() {
  companion object {
    private const val TAG = "omtn-oauth"

    /** The Android shell serves its pages from this origin (lib.rs). */
    private const val LOCAL_SHELL_PAGE_PREFIX = "http://tauri.localhost/"

    /** Event name the page listens on (shell_bridge.js OAUTH_HANDOFF_DOM_EVENT). */
    private const val OAUTH_HANDOFF_DOM_EVENT = "omt:android-oauth-handoff"
  }

  private var mainWebView: WebView? = null
  private var pageSessionHost: PageSessionHost? = null
  private var pendingPageFileCallback: ValueCallback<Array<Uri>>? = null
  private var pageFileChooserLauncher: ActivityResultLauncher<Intent>? = null
  private var latestInsets: ShellInsets = ShellInsets()
  private var networkCallback: ConnectivityManager.NetworkCallback? = null

  // The initial values preserve the existing dark native surfaces until the
  // first omta palette arrives through the optional Rust command.
  private data class OmtnTheme(
    val dark: Boolean,
    val background: Int,
    val foreground: Int,
    val accent: Int,
  )

  @Volatile private var omtnTheme = OmtnTheme(
    dark = true,
    background = Color.parseColor("#1a1a1a"),
    foreground = Color.parseColor("#e8e8e8"),
    accent = Color.parseColor("#4ade80"),
  )
  private var exitDialog: AlertDialog? = null

  // Whether the terminal page has finished loading. Updated from
  // RustWebViewClient.onPageStarted/onPageFinished (patched in build.rs) via
  // onShellPageStarted/onShellPageFinished. The Back handler uses this to tell
  // a successfully rendered terminal (Back ⇒ in-page back / exit, never kick
  // the user out of their session) from a stuck white-screen load (Back ⇒
  // return to the connection form with the cached URL preserved via ?edit=1).
  @Volatile private var terminalLoaded: Boolean = false

  // Cached omta language ("zh"/"en") read from the page's localStorage so the
  // native Back-exit dialog can match the in-app language. Null until the
  // terminal page reports it; falls back to the system locale at dialog time.
  @Volatile private var cachedLang: String? = null

  // issue #16 W1-01 step 2: the code the sign-in browser handed back through
  // `omt-oauth://callback?code=…&state=…` (see OAuthReturn.kt), waiting for
  // the local shell page to take it. The page that started the flow
  // listens for it (shell_bridge.js onOAuthHandoff) and only acts on the
  // state it is waiting for — any app or web page can open this scheme, so
  // the link itself proves nothing.
  @Volatile private var pendingOAuthHandoff: OAuthReturn.Handoff? = null

  override fun onWebViewCreate(webView: WebView) {
    runOrShowFatalNativeError("MainActivity.onWebViewCreate") {
      mainWebView = webView
      webView.addJavascriptInterface(AndroidInsetsBridge(this), "__OMT_ANDROID_NATIVE_INSETS__")
      pageSessionHost = PageSessionHost(this, webView, omtnTheme.background)
      super.onWebViewCreate(webView)
      dispatchInsetsToWebView(latestInsets)
    }
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    runOrShowFatalNativeError("MainActivity.onCreate") {
      enableEdgeToEdge()
      pageFileChooserLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
      ) { result ->
        val cb = pendingPageFileCallback
        pendingPageFileCallback = null
        if (cb != null) {
          val uris = WebChromeClient.FileChooserParams.parseResult(result.resultCode, result.data)
          cb.onReceiveValue(uris)
        }
      }
      super.onCreate(savedInstanceState)
      if (CrashGuard.showPendingCrashIfPresent(this)) {
        finish()
        return@runOrShowFatalNativeError
      }
      // A cold start straight from the browser's return link. No flow can
      // be waiting yet, but the page is told all the same once it is up.
      noteOAuthReturn(intent)
      installWindowInsetsBridge()
      installBackRecovery()
    }
  }

  // launchMode=singleTask: while the app runs, the browser's `omt-oauth://`
  // open lands here (the Activity is brought forward) instead of in onCreate.
  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    noteOAuthReturn(intent)
  }

  private fun noteOAuthReturn(intent: Intent?) {
    val link = intent?.dataString
    when (val ret = OAuthReturnParser.parse(link, dev = packageName.endsWith(".dev"))) {
      is OAuthReturn.Handoff -> {
        pendingOAuthHandoff = ret
        deliverPendingOAuthHandoff()
      }
      // The older hop (`omt-oauth://done`) only brings the app back; its
      // flow polls omts and needs nothing delivered.
      OAuthReturn.Done -> Unit
      OAuthReturn.Rejected ->
        if (!link.isNullOrEmpty()) Log.w(TAG, "ignored an omt-oauth link that is not a valid return")
    }
  }

  /**
   * Hands the stored code to the page — only into the local shell page,
   * never into whatever else the WebView might be showing. Reached from
   * onNewIntent (page already up: the usual case) and onShellPageFinished
   * (the link arrived before the page existed). Values are in the shape the
   * parser accepted (printable path/query text, hex state), so they cannot
   * break out of the string literals below.
   */
  private fun deliverPendingOAuthHandoff() {
    val handoff = pendingOAuthHandoff ?: return
    val webView = mainWebView ?: return
    val pageUrl = webView.url ?: return
    if (!pageUrl.startsWith(LOCAL_SHELL_PAGE_PREFIX)) return
    pendingOAuthHandoff = null
    val script = "(function(){window.dispatchEvent(new CustomEvent('" +
      OAUTH_HANDOFF_DOM_EVENT + "',{detail:{code:" + jsString(handoff.code) +
      ",state:" + jsString(handoff.state) + "}}));})()"
    webView.post { webView.evaluateJavascript(script, null) }
  }

  /**
   * Called by the Rust theme bridge through JNI. JNI may run on a worker
   * thread, so all Activity, WebView, dialog, and system-bar mutations are
   * posted to Android's UI thread here.
   */
  fun applyOmtnTheme(dark: Boolean, background: Int, foreground: Int, accent: Int) {
    val theme = OmtnTheme(dark, background, foreground, accent)
    runOnUiThread { applyOmtnThemeOnUiThread(theme) }
  }

  private fun applyOmtnThemeOnUiThread(theme: OmtnTheme) {
    omtnTheme = theme
    window.decorView.setBackgroundColor(theme.background)
    window.statusBarColor = theme.background
    window.navigationBarColor = theme.background
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
      window.navigationBarDividerColor = theme.background
    }
    mainWebView?.setBackgroundColor(theme.background)
    pageSessionHost?.applyThemeBackground(theme.background)

    // Keep the existing immersive/normal bar visibility policy. Only the
    // icon appearance changes with the selected palette.
    val controller = WindowCompat.getInsetsController(window, window.decorView)
    controller.isAppearanceLightStatusBars = !theme.dark
    controller.isAppearanceLightNavigationBars = !theme.dark
    exitDialog?.let { styleExitDialog(it, theme) }
  }

  /**
   * Called by RustWebViewClient (patched in build.rs) on every page start.
   * Marks the terminal as not-yet-loaded so a re-navigation or a failed load
   * is treated as "in progress" until onPageFinished fires for a terminal URL.
   */
  fun onShellPageStarted(url: String?) {
    terminalLoaded = false
  }

  /**
   * Called by RustWebViewClient (patched in build.rs) when a page finishes
   * loading. Only a finished terminal.html counts as "loaded successfully".
   */
  fun onShellPageFinished(url: String?) {
    terminalLoaded = url != null && url.contains("terminal")
    if (url != null && url.startsWith(LOCAL_SHELL_PAGE_PREFIX)) {
      deliverPendingOAuthHandoff()
    } else {
      // A handback nobody could be waiting for any more is not kept around.
      pendingOAuthHandoff = null
    }
    if (terminalLoaded) {
      // Read omta's chosen language so the native Back-exit dialog matches it
      // (omta stores it in localStorage["omt_lang"]). The callback runs async
      // on the main thread; cachedLang is @Volatile.
      mainWebView?.evaluateJavascript(
        "(function(){try{return localStorage.getItem('omt_lang')||''}catch(e){return ''}})()"
      ) { result ->
        val lang = result?.trim { it == '"' || it == '\'' || it.isWhitespace() }.orEmpty()
        cachedLang = lang.takeIf { it == "zh" || it == "en" }
      }
    }
  }

  /**
   * Android Back semantics for the shell:
   *  - terminal.html loaded successfully ⇒ stay in the session (in-page back
   *    if there is history, otherwise exit). Never kick the user back to the
   *    connection form — the previous behavior wiped the cached omts URL via
   *    ?reset=1, forcing a full re-entry every time Back was pressed.
   *  - terminal.html up but never finished (white-screen / parser hang) ⇒
   *    escape to the connection form with the cached URL preserved (?edit=1
   *    pre-fills it instead of clearing).
   *  - connection form (onboarding) ⇒ exit. Reopening returns straight to the
   *    terminal because the cached URL auto-redirects, so this is a safe
   *    "cancel" that also avoids a Back loop with the failed-terminal escape.
   *  - anywhere else (e.g. OAuth callback) ⇒ in-page back if any, else exit.
   */
  private fun installBackRecovery() {
    onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
      override fun handleOnBackPressed() {
        val webView = mainWebView
        val url = webView?.url.orEmpty()
        fun exitApp() {
          isEnabled = false
          onBackPressedDispatcher.onBackPressed()
        }
        when {
          url.contains("terminal") && terminalLoaded -> {
            if (pageSessionHost?.handleBackPressed() == true) {
              return
            }
            // The page gets first refusal: a popup (Settings, dialogs,
            // dropdowns) consumes the back gesture via window.__omtShellBack
            // (armed next to the popup-ESC router); only a page with nothing
            // open answers false and this falls through to the
            // webview-history / exit-confirm semantics.
            askPageToConsumeBack(webView) { consumed ->
              if (!consumed) {
                if (webView != null && webView.canGoBack()) webView.goBack() else showExitConfirmDialog()
              }
            }
          }
          url.contains("terminal") ->
            webView?.loadUrl("http://tauri.localhost/onboarding.html?edit=1")
          url.contains("onboarding") -> exitApp()
          else -> {
            if (webView != null && webView.canGoBack()) webView.goBack() else exitApp()
          }
        }
      }
    })
  }

  /**
   * One JS round-trip asking the page whether IT owns this back press (a
   * settings/help view is up, or a popup is open). The callback runs on the
   * UI thread (evaluateJavascript contract). Old pages without the hook
   * answer false — behavior is unchanged for them, so no OMTN_CONTRACT bump
   * (runtime-probeable capability).
   */
  private fun askPageToConsumeBack(webView: WebView?, onDecision: (Boolean) -> Unit) {
    if (webView == null) {
      onDecision(false)
      return
    }
    webView.evaluateJavascript(
      "(function(){try{return !!(window.__omtShellBack && window.__omtShellBack())}catch(e){return false}})()"
    ) { result -> onDecision(result == "true") }
  }

  /**
   * Confirm before leaving the app from a loaded terminal. The terminal is the
   * end of the back stack, so a stray Back press shouldn't kick the user out
   * to the launcher/home without consent. "Cancel" keeps them in the session.
   * "Exit" finishes the activity (same as the system Back default).
   */
  private fun showExitConfirmDialog() {
    // Rapid double-back fires two evaluateJavascript callbacks; without
    // this guard both land here and stack two dialogs (codex review
    // round 2, 2026-10-31).
    if (exitDialog?.isShowing == true) return
    val lang = cachedLang ?: java.util.Locale.getDefault().language
    val zh = lang == "zh"
    val dialog = AlertDialog.Builder(this)
      .setTitle(if (zh) "退出 Oh My Term" else "Exit Oh My Term")
      .setMessage(if (zh) "确定要退出应用吗？" else "Exit the app?")
      .setPositiveButton(if (zh) "退出" else "Exit") { _, _ -> finish() }
      .setNegativeButton(if (zh) "取消" else "Cancel", null)
      .create()
    exitDialog = dialog
    dialog.setOnShowListener {
      styleExitDialog(dialog, omtnTheme)
    }
    dialog.setOnDismissListener {
      if (exitDialog === dialog) exitDialog = null
    }
    dialog.show()
  }

  private fun styleExitDialog(dialog: AlertDialog, theme: OmtnTheme) {
    dialog.window?.setBackgroundDrawable(ColorDrawable(theme.background))
    dialog.findViewById<android.widget.TextView>(android.R.id.title)
      ?.setTextColor(theme.foreground)
    dialog.findViewById<android.widget.TextView>(android.R.id.message)
      ?.setTextColor(theme.foreground)
    dialog.getButton(AlertDialog.BUTTON_POSITIVE)?.setTextColor(theme.accent)
    dialog.getButton(AlertDialog.BUTTON_NEGATIVE)?.setTextColor(theme.foreground)
  }

  override fun onWindowFocusChanged(hasFocus: Boolean) {
    super.onWindowFocusChanged(hasFocus)
    if (hasFocus) {
      runOrShowFatalNativeError("MainActivity.onWindowFocusChanged") {
        syncSystemBarsForCurrentOrientation()
      }
    }
  }

  /**
   * Leaving the app while the soft keyboard is up must not resurrect the
   * keyboard on return. The WebView's hidden terminal textarea keeps its
   * VIEW focus across onPause; when the window regains focus, ViewRootImpl /
   * Chromium sees an editable focused view and re-opens the IME on its own.
   * Drop the view focus here (and blur the DOM focus as belt-and-braces) so
   * there is nothing editable focused for the system to restore. Tapping the
   * terminal afterwards re-focuses and opens the keyboard as usual — it just
   * no longer returns uninvited.
   */
  override fun onPause() {
    runOrShowFatalNativeError("MainActivity.onPause") {
      mainWebView?.let { webView ->
        webView.clearFocus()
        webView.evaluateJavascript(
          "(function(){try{document.activeElement&&document.activeElement.blur()}catch(e){}})()",
          null,
        )
      }
    }
    super.onPause()
  }

  override fun onResume() {
    super.onResume()
    // Belt and braces: even if some view regained focus between pause and
    // resume, start the window with the IME hidden. This gates the automatic
    // state restore only — user-initiated show requests (tapping an input)
    // still open the keyboard.
    window.setSoftInputMode(android.view.WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_HIDDEN)
    // gitea #10: Play may have settled a purchase (or a pending order)
    // while the app was backgrounded — the Play-variant Billing object
    // re-queries on foreground. Reflection keeps src/main decoupled from
    // the play sourceset: direct-install builds have no such class, and
    // this is a silent no-op there.
    runCatching {
      Class.forName("com.ohmyterm.mobile.Billing")
        .getDeclaredMethod("onForeground")
        .invoke(null)
    }
  }

  private var networkChangeId = 0

  override fun onStart() {
    super.onStart()
    mainWebView?.evaluateJavascript("window.dispatchEvent(new CustomEvent('omt:mobile-visible',{detail:true}))", null)
    val connectivity = getSystemService(ConnectivityManager::class.java) ?: return
    val callback = object : ConnectivityManager.NetworkCallback() {
      private var initialized = false
      private var current: Network? = null
      private var properties: LinkProperties? = null
      private var networkKind = "unknown"

      override fun onAvailable(network: Network) {
        if (current == network) return
        current = network
        properties = null
        if (initialized) dispatchNetworkPathChange()
        initialized = true
      }

      override fun onLost(network: Network) {
        if (current != network) return
        current = null
        properties = null
        dispatchNetworkPathChange("status_change")
        onNetworkKind("none")
      }

      override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) {
        if (current != network) return
        onNetworkKind(when {
          capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
          capabilities.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
          capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "ethernet"
          capabilities.hasTransport(NetworkCapabilities.TRANSPORT_BLUETOOTH) -> "bluetooth"
          else -> "other"
        })
      }

      private fun onNetworkKind(kind: String) {
        if (networkKind == kind) return
        val previous = networkKind
        networkKind = kind
        dispatchNetworkDiagnostic("omt:network-type", "{id:$networkChangeId,network:'$kind',previousNetwork:'$previous'}")
      }

      override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
        if (current != network) return
        val previous = properties
        properties = linkProperties
        if (previous != null && (
            previous.interfaceName != linkProperties.interfaceName ||
            previous.linkAddresses.toSet() != linkProperties.linkAddresses.toSet() ||
            previous.routes.toSet() != linkProperties.routes.toSet()
        )) dispatchNetworkPathChange()
      }
    }
    try {
      connectivity.registerDefaultNetworkCallback(callback, Handler(Looper.getMainLooper()))
      networkCallback = callback
    } catch (e: RuntimeException) {
      Log.w(TAG, "could not subscribe to network path changes", e)
    }
  }

  override fun onStop() {
    mainWebView?.evaluateJavascript("window.dispatchEvent(new CustomEvent('omt:mobile-visible',{detail:false}))", null)
    networkCallback?.let { callback ->
      getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(callback)
    }
    networkCallback = null
    super.onStop()
  }

  private fun dispatchNetworkPathChange(kind: String = "path_change") {
    networkChangeId++
    dispatchNetworkDiagnostic("omt:network-path-changed", "{id:$networkChangeId,kind:'$kind'}")
  }

  private fun dispatchNetworkDiagnostic(event: String, detail: String) {
    val view = mainWebView ?: return
    if (view.url?.startsWith(LOCAL_SHELL_PAGE_PREFIX) != true) return
    view.evaluateJavascript("window.dispatchEvent(new CustomEvent('$event', {detail:$detail}))", null)
  }

  fun refreshAndroidShellLayout() {
    dispatchInsetsToWebView(latestInsets)
  }

  /**
   * Called by RustWebViewClient (patched in build.rs) when the WebView
   * renderer process dies (system memory reclaim of the sandboxed process,
   * or a renderer crash). The framework default is to KILL the whole app
   * process — the "silent flash-exit" field reports (gpu diagnose
   * omt-crash.md, 2026-09-24). The patched client returns true (host
   * survives) and hands the dead view here.
   *
   * Recovery is IN-PLACE: a reload() on the view asks the WebView to spin
   * up a fresh renderer for the same view — when the build supports it the
   * page reloads and reconnects with no restart, no extra permissions, and
   * no process flash. Every restart-based alternative is emulator-tested
   * dead: a startActivity relaunch dies with the exiting process ("app
   * died, no saved state"), plain alarms are BAL_BLOCKed once the process
   * is gone, the API-34 ActivityOptions BAL mode throws at PendingIntent
   * creation, and alarm-clock alarms need SCHEDULE_EXACT_ALARM (denied by
   * default on API 34+). A 60s / 3-strikes window stops the reload
   * attempts when the renderer keeps dying — the activity just closes and
   * waits for a manual relaunch.
   */
  fun onShellRendererGone(view: WebView) {
    Log.e("MainActivity", "shell renderer gone — attempting in-place reload")
    // Deliberately NO destroy() call on the dead view: wry's native layer
    // still holds callbacks into this webview, and destroying it under
    // their feet aborts the process (FORTIFY pthread_mutex_lock on a
    // destroyed mutex — emulator-reproduced; very likely the four
    // unidentified native aborts in the gpu diagnose report). mainWebView
    // keeps pointing at the view on purpose: the whole bet of the
    // in-place reload is that the SAME view object comes back with a
    // fresh renderer.
    if (rendererRestartsTooFrequent()) {
      Log.e("MainActivity", "renderer keeps dying — giving up in-place recovery")
      finish()
      return
    }
    noteRendererRestart()
    // In-place recovery: a reload on the dead view asks the WebView to
    // spin up a FRESH renderer for the same view — when the build supports
    // it, the page reloads and reconnects with no restart at all. If the
    // new renderer dies again, onRenderProcessGone fires again and the
    // storm guard above takes over.
    view.postDelayed({ runCatching { view.reload() } }, 150)
  }

  /**
   * Restart-storm guard: timestamps of the recent renderer-gone restarts,
   * persisted in SharedPreferences (process restarts wipe memory). Three or
   * more inside a minute reads as "the renderer cannot stay up" — looping
   * the restart would only burn battery and flash the UI.
   */
  private fun rendererRestartsTooFrequent(): Boolean {
    return recentRendererRestarts().size >= 3
  }

  private fun noteRendererRestart() {
    val stamps = (recentRendererRestarts() + System.currentTimeMillis()).toLongArray()
    getSharedPreferences("omt_renderer_restart_guard", MODE_PRIVATE)
      .edit()
      .putString("restarts", stamps.joinToString(","))
      .commit()
  }

  private fun recentRendererRestarts(): List<Long> {
    val raw = getSharedPreferences("omt_renderer_restart_guard", MODE_PRIVATE)
      .getString("restarts", null) ?: return emptyList()
    val cutoff = System.currentTimeMillis() - 60_000
    return raw.split(",").mapNotNull { it.toLongOrNull() }.filter { it >= cutoff }
  }

  override fun dispatchKeyEvent(event: KeyEvent): Boolean {
    return runOrShowFatalNativeError("MainActivity.dispatchKeyEvent", true) {
      if (event.action == KeyEvent.ACTION_DOWN && shouldBridgeShortcut(event)) {
        dispatchShellKeydown(event)
        return@runOrShowFatalNativeError true
      }
      super.dispatchKeyEvent(event)
    }
  }

  private fun runOrShowFatalNativeError(stage: String, block: () -> Unit) {
    CrashGuard.runOrShowFatalNativeError(this, stage, block)
  }

  private fun <T> runOrShowFatalNativeError(stage: String, fallback: T, block: () -> T): T {
    return CrashGuard.runOrShowFatalNativeError(this, stage, fallback, block)
  }

  private fun shouldBridgeShortcut(event: KeyEvent): Boolean {
    val device = event.device ?: return false
    if (device.keyboardType == InputDevice.KEYBOARD_TYPE_NONE) return false

    val ctrlLike = event.isCtrlPressed || event.isMetaPressed
    if (event.keyCode == KeyEvent.KEYCODE_F5) return true
    if (event.isAltPressed && (event.keyCode == KeyEvent.KEYCODE_DPAD_LEFT || event.keyCode == KeyEvent.KEYCODE_DPAD_RIGHT)) {
      return true
    }
    if (!ctrlLike) return false

    return when (event.keyCode) {
      KeyEvent.KEYCODE_W,
      KeyEvent.KEYCODE_N,
      KeyEvent.KEYCODE_R,
      KeyEvent.KEYCODE_L,
      KeyEvent.KEYCODE_T,
      KeyEvent.KEYCODE_F,
      KeyEvent.KEYCODE_O,
      KeyEvent.KEYCODE_P -> true
      else -> false
    }
  }

  private fun dispatchShellKeydown(event: KeyEvent) {
    val webView = mainWebView ?: return
    val plainUnicodeChar = event.getUnicodeChar(0)
    val key = when (event.keyCode) {
      KeyEvent.KEYCODE_F5 -> "F5"
      KeyEvent.KEYCODE_DPAD_LEFT -> "ArrowLeft"
      KeyEvent.KEYCODE_DPAD_RIGHT -> "ArrowRight"
      else -> plainUnicodeChar.takeIf { it > 0 }?.toChar()?.lowercaseChar()?.toString()
        ?: KeyEvent.keyCodeToString(event.keyCode).removePrefix("KEYCODE_")
    }
    val code = when (event.keyCode) {
      KeyEvent.KEYCODE_F5 -> "F5"
      KeyEvent.KEYCODE_DPAD_LEFT -> "ArrowLeft"
      KeyEvent.KEYCODE_DPAD_RIGHT -> "ArrowRight"
      else -> "Key" + KeyEvent.keyCodeToString(event.keyCode).removePrefix("KEYCODE_")
    }
    val script = """
      (function () {
        const evt = new KeyboardEvent('keydown', {
          key: ${jsString(key)},
          code: ${jsString(code)},
          ctrlKey: ${event.isCtrlPressed},
          altKey: ${event.isAltPressed},
          shiftKey: ${event.isShiftPressed},
          metaKey: ${event.isMetaPressed},
          repeat: ${event.repeatCount > 0},
          bubbles: true,
          cancelable: true
        });
        window.dispatchEvent(evt);
        document.dispatchEvent(evt);
      })();
    """.trimIndent()
    webView.evaluateJavascript(script, null)
  }

  private fun jsString(value: String): String {
    return "\"" + value
      .replace("\\", "\\\\")
      .replace("\"", "\\\"") + "\""
  }

  private fun installWindowInsetsBridge() {
    val decorView = window.decorView
    ViewCompat.setOnApplyWindowInsetsListener(decorView) { _, insets ->
      syncSystemBarsForCurrentOrientation()
      latestInsets = shellInsetsFrom(insets)
      dispatchInsetsToWebView(latestInsets)
      insets
    }
    decorView.post {
      syncSystemBarsForCurrentOrientation()
      ViewCompat.requestApplyInsets(decorView)
      ViewCompat.getRootWindowInsets(decorView)?.let { insets ->
        latestInsets = shellInsetsFrom(insets)
        dispatchInsetsToWebView(latestInsets)
      }
    }
  }

  private fun shellInsetsFrom(insets: WindowInsetsCompat): ShellInsets {
    val isLandscape = resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
    val safeTop = cssPxFromPhysicalPx(maxOf(
      insets.getInsets(WindowInsetsCompat.Type.statusBars()).top,
      insets.getInsets(WindowInsetsCompat.Type.displayCutout()).top,
    ))
    val systemBarsInsets = insets.getInsets(WindowInsetsCompat.Type.systemBars())
    val navBarsIgnoring = insets.getInsetsIgnoringVisibility(WindowInsetsCompat.Type.navigationBars())
    val cutoutInsets = insets.getInsets(WindowInsetsCompat.Type.displayCutout())
    val gestureInsets = insets.getInsets(WindowInsetsCompat.Type.systemGestures())
    // In immersive landscape we hide systemBars(), which zeroes out systemBarsInsets
    // on the non-cutout side. Preserve the navigation/gesture safe area (equivalent to
    // the portrait bottom inset) on both horizontal edges so right-side controls stay
    // clear of rounded corners and edge-back swipe zones.
    val landscapeEdgeFloor = if (isLandscape) {
      maxOf(
        cssPxFromPhysicalPx(navBarsIgnoring.bottom),
        cssPxFromPhysicalPx(navBarsIgnoring.left),
        cssPxFromPhysicalPx(navBarsIgnoring.right),
        16,
      )
    } else {
      0
    }
    val safeLeft = maxOf(
      cssPxFromPhysicalPx(maxOf(systemBarsInsets.left, navBarsIgnoring.left, cutoutInsets.left)),
      if (isLandscape) maxOf(landscapeEdgeFloor, minOf(cssPxFromPhysicalPx(gestureInsets.left), 28)) else 0,
    )
    val safeRight = maxOf(
      cssPxFromPhysicalPx(maxOf(systemBarsInsets.right, navBarsIgnoring.right, cutoutInsets.right)),
      if (isLandscape) maxOf(landscapeEdgeFloor, minOf(cssPxFromPhysicalPx(gestureInsets.right), 28)) else 0,
    )
    val safeBottom = cssPxFromPhysicalPx(systemBarsInsets.bottom)
    val imeVisible = insets.isVisible(WindowInsetsCompat.Type.ime())
    val imeBottom = if (imeVisible) {
      cssPxFromPhysicalPx(insets.getInsets(WindowInsetsCompat.Type.ime()).bottom)
    } else {
      0
    }
    return ShellInsets(
      safeTop = safeTop,
      safeLeft = safeLeft,
      safeRight = safeRight,
      safeBottom = safeBottom,
      imeBottom = imeBottom,
      imeVisible = imeVisible,
      terminalBottomGap = if (imeVisible || isLandscape) 0 else safeBottom,
      isLandscape = isLandscape,
      immersiveLandscape = isLandscape,
    )
  }

  private fun syncSystemBarsForCurrentOrientation() {
    val controller = WindowCompat.getInsetsController(window, window.decorView)
    controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    controller.isAppearanceLightStatusBars = !omtnTheme.dark
    controller.isAppearanceLightNavigationBars = !omtnTheme.dark
    if (resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE) {
      controller.hide(WindowInsetsCompat.Type.systemBars())
    } else {
      controller.show(WindowInsetsCompat.Type.systemBars())
    }
  }

  private fun cssPxFromPhysicalPx(physicalPx: Int): Int {
    val density = resources.displayMetrics.density.toDouble().takeIf { it > 0.0 } ?: 1.0
    return (physicalPx.toDouble() / density).roundToInt()
  }

  private fun dispatchInsetsToWebView(insets: ShellInsets) {
    val webView = mainWebView ?: return
    val script = """
      (function () {
        const payload = {
          safeTop: ${insets.safeTop},
          safeLeft: ${insets.safeLeft},
          safeRight: ${insets.safeRight},
          safeBottom: ${insets.safeBottom},
          imeBottom: ${insets.imeBottom},
          imeVisible: ${insets.imeVisible},
          terminalBottomGap: ${insets.terminalBottomGap},
          isLandscape: ${insets.isLandscape},
          immersiveLandscape: ${insets.immersiveLandscape}
        };
        window.__OMT_ANDROID_INSETS__ = payload;
        const root = document.documentElement;
        if (root) {
          root.style.setProperty('--omt-safe-top', payload.safeTop + 'px');
          root.style.setProperty('--omt-safe-left', payload.safeLeft + 'px');
          root.style.setProperty('--omt-safe-right', payload.safeRight + 'px');
          root.style.setProperty('--omt-safe-bottom', payload.safeBottom + 'px');
          root.style.setProperty('--omt-ime-bottom', payload.imeBottom + 'px');
          root.style.setProperty('--omt-terminal-bottom-gap', payload.terminalBottomGap + 'px');
          root.style.setProperty('--omt-landscape-sidebar-width', 'calc(var(--sidebar-width, 260px) + ' + payload.safeLeft + 'px)');
          const terminalArea = document.getElementById('terminalArea');
          const terminalRect = terminalArea?.getBoundingClientRect?.();
          root.style.setProperty('--omt-terminal-area-left', Math.max(0, Math.round(terminalRect?.left || 0)) + 'px');
          root.style.setProperty('--omt-terminal-area-width', Math.max(0, Math.round(terminalRect?.width || window.innerWidth || 0)) + 'px');
          root.dataset.omtImeVisible = payload.imeVisible ? '1' : '0';
          root.dataset.omtLandscape = payload.isLandscape ? '1' : '0';
          root.dataset.omtImmersiveLandscape = payload.immersiveLandscape ? '1' : '0';
        }
        const styleId = 'omt-android-shell-overrides';
        const styleText = payload.immersiveLandscape ? `
html[data-omt-immersive-landscape="1"] #app { padding-bottom: 0 !important; }
html[data-omt-immersive-landscape="1"] body:not(.omt-split-active) #header { display:flex!important; padding-top:0!important; padding-right:calc(12px + var(--omt-safe-right, 0px))!important; padding-bottom:4px!important; padding-left:calc(12px + var(--omt-safe-left, 0px))!important; min-height:38px!important; }
html[data-omt-immersive-landscape="1"] body:not(.omt-split-active) #header h1 { display:none!important; }
html[data-omt-immersive-landscape="1"] body:not(.omt-split-active) #headerControls { display:flex!important; }
html[data-omt-immersive-landscape="1"] body:not(.omt-split-active) #sessionLabel { display:none!important; }
html[data-omt-immersive-landscape="1"] body:not(.omt-split-active) #sessionLabelMobile { display:inline-block!important; max-width:32vw!important; }
html[data-omt-immersive-landscape="1"] body:not(.omt-split-active) #desktopChordShortcuts { display:none!important; }
@media (min-width: 641px) and (min-height: 501px) {
  html[data-omt-immersive-landscape="1"] body:not(.omt-split-active):not(.omt-layout-mobile) #sidebar { width:calc(var(--sidebar-width, 260px) + var(--omt-safe-left, 0px))!important; min-width:calc(150px + var(--omt-safe-left, 0px))!important; max-width:40vw!important; padding-left:var(--omt-safe-left, 0px)!important; }
  html[data-omt-immersive-landscape="1"] body:not(.omt-split-active):not(.omt-layout-mobile) #sidebar.collapsed { width:calc(44px + var(--omt-safe-left, 0px))!important; min-width:calc(44px + var(--omt-safe-left, 0px))!important; }
}
html[data-omt-immersive-landscape="1"] body:not(.omt-split-active) #softKeyboard { position:fixed!important; left:var(--omt-terminal-area-left, 0px)!important; width:var(--omt-terminal-area-width, 100%)!important; bottom:0!important; z-index:45!important; }
        ` : '';
        let styleEl = document.getElementById(styleId);
        if (!styleEl) {
          styleEl = document.createElement('style');
          styleEl.id = styleId;
          document.head?.appendChild(styleEl);
        }
        styleEl.textContent = styleText;
        window.dispatchEvent(new CustomEvent('omt:android-insets', { detail: payload }));
      })();
    """.trimIndent()
    webView.post {
      webView.evaluateJavascript(script, null)
    }
  }

  private data class ShellInsets(
    val safeTop: Int = 0,
    val safeLeft: Int = 0,
    val safeRight: Int = 0,
    val safeBottom: Int = 0,
    val imeBottom: Int = 0,
    val imeVisible: Boolean = false,
    val terminalBottomGap: Int = 0,
    val isLandscape: Boolean = false,
    val immersiveLandscape: Boolean = false,
  ) {
    fun toJson(): String {
      return """{"safeTop":$safeTop,"safeLeft":$safeLeft,"safeRight":$safeRight,"safeBottom":$safeBottom,"imeBottom":$imeBottom,"imeVisible":$imeVisible,"terminalBottomGap":$terminalBottomGap,"isLandscape":$isLandscape,"immersiveLandscape":$immersiveLandscape}"""
    }
  }

  internal fun launchPageFileChooser(
    filePathCallback: ValueCallback<Array<Uri>>,
    fileChooserParams: WebChromeClient.FileChooserParams?,
  ): Boolean {
    pendingPageFileCallback?.onReceiveValue(null)
    pendingPageFileCallback = filePathCallback
    val launcher = pageFileChooserLauncher
    if (launcher == null) {
      pendingPageFileCallback = null
      filePathCallback.onReceiveValue(null)
      return false
    }
    return try {
      val intent = fileChooserParams?.createIntent() ?: Intent(Intent.ACTION_GET_CONTENT).apply {
        addCategory(Intent.CATEGORY_OPENABLE)
        type = "*/*"
      }
      launcher.launch(intent)
      true
    } catch (t: Throwable) {
      Log.w(TAG, "launchPageFileChooser failed: ${t.message}")
      pendingPageFileCallback = null
      filePathCallback.onReceiveValue(null)
      false
    }
  }

  // ---- Page Session JNI entry points (called from Rust omtn-android::page_session) ----

  fun pageSessionOpen(
    pageId: String,
    url: String,
    initScript: String,
    x: Double,
    y: Double,
    w: Double,
    h: Double,
    visible: Boolean,
    focus: Boolean,
    ephemeral: Boolean,
  ) {
    pageSessionHost?.open(pageId, url, initScript, x, y, w, h, visible, focus, ephemeral)
  }

  fun pageSessionSetBounds(
    pageId: String,
    x: Double,
    y: Double,
    w: Double,
    h: Double,
    visible: Boolean,
    focus: Boolean,
  ) {
    pageSessionHost?.setBounds(pageId, x, y, w, h, visible, focus)
  }

  fun pageSessionNavigate(pageId: String, url: String) {
    pageSessionHost?.navigate(pageId, url)
  }

  fun pageSessionReload(pageId: String) {
    pageSessionHost?.reload(pageId)
  }

  fun pageSessionHistory(pageId: String, direction: String) {
    pageSessionHost?.history(pageId, direction)
  }

  fun pageSessionEval(pageId: String, script: String) {
    pageSessionHost?.evalJs(pageId, script)
  }

  fun pageSessionSetPersistScripts(pageId: String, scriptsJson: String) {
    pageSessionHost?.setPersistScripts(pageId, scriptsJson)
  }

  fun pageSessionClose(pageId: String) {
    pageSessionHost?.close(pageId)
  }

  fun pageSessionCloseAll() {
    pageSessionHost?.closeAll()
  }

  override fun onDestroy() {
    pendingPageFileCallback?.onReceiveValue(null)
    pendingPageFileCallback = null
    pageSessionHost?.closeAll()
    pageSessionHost = null
    super.onDestroy()
  }

  private class AndroidInsetsBridge(private val activity: MainActivity) {
    @JavascriptInterface
    fun readInsets(): String = activity.latestInsets.toJson()
  }
}
