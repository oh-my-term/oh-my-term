package com.ohmyterm.mobile

import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.util.Log
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.DownloadListener
import android.webkit.JavascriptInterface
import android.webkit.URLUtil
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import org.json.JSONArray
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import kotlin.math.roundToInt

/**
 * Manages native embedded Android WebView instances for Page Sessions,
 * overlaid inside `android.R.id.content` at the exact CSS viewport rectangle
 * reported by omta (`page_session_open` / `page_session_set_bounds`).
 *
 * All View / WebView mutations run on Android's UI thread. JS -> Rust bridge
 * messages arrive on WebView's JavaBridge background thread and forward
 * directly into Rust via JNI (`nativePageBridgeReport`).
 */
class PageSessionHost(
  private val activity: MainActivity,
  private val mainWebView: WebView,
  initialBgColor: Int,
) {
  companion object {
    private const val TAG = "omtn-page-session"
    private const val MAX_DOWNLOAD_BYTES: Long = 50L * 1024L * 1024L
    private const val BRIDGE_INTERFACE_NAME = "__omtAndroidPageBridge"

    @JvmStatic
    external fun nativePageBridgeReport(pageId: String, payloadJson: String)

    @JvmStatic
    external fun nativePageDownloadFinished(
      pageId: String,
      id: String,
      filename: String,
      path: String,
      url: String,
      sizeBytes: Long,
      success: Boolean,
    )

    internal fun isAllowedPageUrl(uri: Uri?): Boolean {
      if (uri == null) return false
      val scheme = uri.scheme?.lowercase() ?: return false
      return when (scheme) {
        "http", "https" -> {
          val host = uri.host?.lowercase() ?: return false
          host != "tauri.localhost" && !host.endsWith(".tauri.localhost")
        }
        "about" -> uri.toString() == "about:blank"
        else -> false
      }
    }

    internal fun normalizeOrigin(rawUrl: String?): String? {
      if (rawUrl.isNullOrBlank()) return null
      return try {
        val u = URL(rawUrl)
        val scheme = u.protocol?.lowercase() ?: return null
        val host = u.host?.lowercase()?.takeIf { it.isNotEmpty() } ?: return null
        val port = u.port
        if (port > 0) "$scheme://$host:$port" else "$scheme://$host"
      } catch (_: Throwable) {
        null
      }
    }

    internal fun sanitizeDownloadFilename(raw: String?): String {
      val base = (raw ?: "")
        .substringAfterLast('/')
        .substringAfterLast('\\')
        .trim()
      val cleaned = buildString {
        for (ch in base) {
          when {
            ch.code in 32..126 && ch !in charArrayOf('/', '\\', ':', '*', '?', '"', '<', '>', '|') -> append(ch)
            ch == ' ' -> append('_')
          }
        }
      }.trim('.', ' ')
      if (cleaned.isEmpty() || cleaned == "." || cleaned == "..") {
        return "download-${System.currentTimeMillis()}"
      }
      return cleaned.take(120)
    }

    internal fun stripWebViewTokensFromUa(ua: String?): String {
      if (ua.isNullOrBlank()) return ""
      return ua
        .replace("; wv)", ")")
        .replace("; wv;", ";")
        .replace(Regex("\\sVersion/\\d+\\.\\d+\\s"), " ")
        .trim()
    }
  }

  private data class PersistScript(
    val origin: String,
    val wrappedCode: String,
  )

  private data class PageEntry(
    val pageId: String,
    val webView: WebView,
    var initScript: String,
    val ephemeral: Boolean,
    @Volatile var persistScripts: List<PersistScript> = emptyList(),
    @Volatile var lastVisible: Boolean = false,
  )

  private val entries = ConcurrentHashMap<String, PageEntry>()
  private val downloadExecutor = Executors.newSingleThreadExecutor { r ->
    Thread(r, "omtn-page-dl").apply { isDaemon = true }
  }
  private var overlayContainer: FrameLayout? = null
  @Volatile private var bgColor: Int = initialBgColor

  private fun ensureOverlayContainerOnUiThread(): FrameLayout? {
    overlayContainer?.let { return it }
    val content = activity.findViewById<ViewGroup>(android.R.id.content) ?: return null
    val container = FrameLayout(activity).apply {
      layoutParams = ViewGroup.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT,
      )
      isClickable = false
      isFocusable = false
    }
    content.addView(container)
    overlayContainer = container
    return container
  }

  fun applyThemeBackground(color: Int) {
    bgColor = color
    activity.runOnUiThread {
      for (entry in entries.values) {
        entry.webView.setBackgroundColor(color)
      }
    }
  }

  @SuppressLint("SetJavaScriptEnabled")
  fun open(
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
    activity.runOnUiThread {
      val container = ensureOverlayContainerOnUiThread()
      if (container == null) {
        Log.w(TAG, "overlay container unavailable for pageId=$pageId")
        return@runOnUiThread
      }
      val existing = entries[pageId]
      if (existing != null) {
        existing.initScript = initScript
        applyBoundsOnUiThread(existing, x, y, w, h, visible, focus)
        val cur = existing.webView.url
        if (cur.isNullOrBlank() || cur != url) {
          existing.webView.loadUrl(url)
        }
        return@runOnUiThread
      }

      val wv = WebView(activity)
      wv.setBackgroundColor(bgColor)
      wv.isFocusable = true
      wv.isFocusableInTouchMode = true

      val settings = wv.settings
      settings.javaScriptEnabled = true
      settings.domStorageEnabled = true
      settings.databaseEnabled = true
      settings.useWideViewPort = true
      settings.loadWithOverviewMode = true
      settings.builtInZoomControls = true
      settings.displayZoomControls = false
      settings.setSupportMultipleWindows(false)
      settings.mediaPlaybackRequiresUserGesture = false
      settings.mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
      settings.javaScriptCanOpenWindowsAutomatically = false
      // Google OAuth / Gemini rejects Android WebViews whose UA advertises `; wv`.
      val cleanUa = stripWebViewTokensFromUa(settings.userAgentString)
      if (cleanUa.isNotEmpty()) {
        settings.userAgentString = cleanUa
      }

      val cm = CookieManager.getInstance()
      cm.setAcceptCookie(true)
      cm.setAcceptThirdPartyCookies(wv, true)

      val entry = PageEntry(
        pageId = pageId,
        webView = wv,
        initScript = initScript,
        ephemeral = ephemeral,
      )

      wv.addJavascriptInterface(AndroidPageBridge(pageId), BRIDGE_INTERFACE_NAME)

      wv.webViewClient = object : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest?): Boolean {
          val uri = request?.url
          if (!isAllowedPageUrl(uri)) {
            Log.w(TAG, "blocked disallowed page navigation pageId=$pageId url=$uri")
            return true
          }
          return false
        }

        override fun onPageCommitVisible(view: WebView?, pageUrl: String?) {
          super.onPageCommitVisible(view, pageUrl)
          if (view != null && isAllowedPageUrl(Uri.parse(pageUrl ?: ""))) {
            view.evaluateJavascript(entry.initScript, null)
          }
        }

        override fun onPageFinished(view: WebView?, pageUrl: String?) {
          super.onPageFinished(view, pageUrl)
          if (!entry.ephemeral) {
            try {
              CookieManager.getInstance().flush()
            } catch (_: Throwable) {
            }
          }
          if (view != null && isAllowedPageUrl(Uri.parse(pageUrl ?: ""))) {
            view.evaluateJavascript(entry.initScript, null)
            reinjectPersistScriptsOnUiThread(entry, pageUrl)
          }
        }
      }

      wv.webChromeClient = object : WebChromeClient() {
        override fun onShowFileChooser(
          webView: WebView?,
          filePathCallback: ValueCallback<Array<Uri>>?,
          fileChooserParams: FileChooserParams?,
        ): Boolean {
          if (filePathCallback == null) return false
          return activity.launchPageFileChooser(filePathCallback, fileChooserParams)
        }
      }

      wv.setDownloadListener(DownloadListener { dlUrl, userAgent, contentDisposition, mimetype, _ ->
        startDownloadAsync(pageId, dlUrl, userAgent, contentDisposition, mimetype)
      })

      entries[pageId] = entry
      container.addView(wv)
      applyBoundsOnUiThread(entry, x, y, w, h, visible, focus)
      wv.loadUrl(url)
    }
  }

  fun setBounds(
    pageId: String,
    x: Double,
    y: Double,
    w: Double,
    h: Double,
    visible: Boolean,
    focus: Boolean,
  ) {
    activity.runOnUiThread {
      val entry = entries[pageId] ?: return@runOnUiThread
      applyBoundsOnUiThread(entry, x, y, w, h, visible, focus)
    }
  }

  private fun applyBoundsOnUiThread(
    entry: PageEntry,
    x: Double,
    y: Double,
    w: Double,
    h: Double,
    visible: Boolean,
    focus: Boolean,
  ) {
    val container = overlayContainer ?: return
    val density = activity.resources.displayMetrics.density.toDouble().takeIf { it > 0.0 } ?: 1.0
    val rootLoc = IntArray(2)
    val mainLoc = IntArray(2)
    container.getLocationInWindow(rootLoc)
    mainWebView.getLocationInWindow(mainLoc)
    val offsetX = mainLoc[0] - rootLoc[0]
    val offsetY = mainLoc[1] - rootLoc[1]

    val wv = entry.webView
    val showNow = visible && w >= 4.0 && h >= 4.0
    entry.lastVisible = showNow

    if (showNow) {
      val leftPx = offsetX + (x * density).roundToInt()
      val topPx = offsetY + (y * density).roundToInt()
      val widthPx = maxOf(1, (w * density).roundToInt())
      val heightPx = maxOf(1, (h * density).roundToInt())
      val lp = (wv.layoutParams as? FrameLayout.LayoutParams)
        ?: FrameLayout.LayoutParams(widthPx, heightPx)
      lp.width = widthPx
      lp.height = heightPx
      lp.leftMargin = leftPx
      lp.topMargin = topPx
      lp.gravity = Gravity.TOP or Gravity.START
      wv.layoutParams = lp
      wv.visibility = View.VISIBLE
      wv.bringToFront()
      wv.onResume()
      if (focus) {
        wv.requestFocus()
      }
    } else {
      // Keep non-zero layout dimensions while INVISIBLE so SPA/JS timers and
      // background page_eval continue working without collapsing the viewport,
      // while ensuring the hidden WebView receives zero touch events.
      val lp = (wv.layoutParams as? FrameLayout.LayoutParams)
        ?: FrameLayout.LayoutParams(
          maxOf(1, (360.0 * density).roundToInt()),
          maxOf(1, (640.0 * density).roundToInt()),
        )
      if (lp.width < 100 || lp.height < 100) {
        lp.width = maxOf(1, (360.0 * density).roundToInt())
        lp.height = maxOf(1, (640.0 * density).roundToInt())
        wv.layoutParams = lp
      }
      if (wv.hasFocus()) {
        wv.clearFocus()
      }
      wv.visibility = View.INVISIBLE
    }
  }

  fun navigate(pageId: String, url: String) {
    activity.runOnUiThread {
      val entry = entries[pageId] ?: return@runOnUiThread
      if (isAllowedPageUrl(Uri.parse(url))) {
        entry.webView.loadUrl(url)
      }
    }
  }

  fun reload(pageId: String) {
    activity.runOnUiThread {
      entries[pageId]?.webView?.reload()
    }
  }

  fun history(pageId: String, direction: String) {
    activity.runOnUiThread {
      val wv = entries[pageId]?.webView ?: return@runOnUiThread
      when (direction) {
        "back" -> if (wv.canGoBack()) wv.goBack()
        "forward" -> if (wv.canGoForward()) wv.goForward()
      }
    }
  }

  fun evalJs(pageId: String, script: String) {
    activity.runOnUiThread {
      val entry = entries[pageId] ?: return@runOnUiThread
      entry.webView.evaluateJavascript(script, null)
    }
  }

  fun setPersistScripts(pageId: String, scriptsJson: String) {
    val parsed = ArrayList<PersistScript>()
    try {
      val arr = JSONArray(scriptsJson)
      for (i in 0 until arr.length()) {
        val obj = arr.optJSONObject(i) ?: continue
        val origin = obj.optString("origin", "")
        val code = obj.optString("code", "")
        if (code.isNotEmpty()) {
          parsed.add(PersistScript(origin = origin, wrappedCode = code))
        }
      }
    } catch (t: Throwable) {
      Log.w(TAG, "failed to parse persistScripts JSON: ${t.message}")
    }
    entries[pageId]?.persistScripts = parsed
  }

  private fun reinjectPersistScriptsOnUiThread(entry: PageEntry, pageUrl: String?) {
    val list = entry.persistScripts
    if (list.isEmpty()) return
    val currentOrigin = normalizeOrigin(pageUrl) ?: return
    for (item in list) {
      if (item.origin == "*" || item.origin.equals(currentOrigin, ignoreCase = true)) {
        entry.webView.evaluateJavascript(item.wrappedCode, null)
      }
    }
  }

  /**
   * Consumes Android Back when an embedded Page Session WebView is currently
   * visible and has in-page history to go back to. Returns false when no
   * visible page WebView can go back, letting MainActivity's normal Back
   * handling (popup dismissal / exit dialog) run.
   */
  fun handleBackPressed(): Boolean {
    for (entry in entries.values) {
      val wv = entry.webView
      if (entry.lastVisible && wv.visibility == View.VISIBLE && wv.canGoBack()) {
        wv.goBack()
        return true
      }
    }
    return false
  }

  fun close(pageId: String) {
    activity.runOnUiThread {
      val entry = entries.remove(pageId) ?: return@runOnUiThread
      destroyWebViewOnUiThread(entry.webView)
    }
  }

  fun closeAll() {
    val snapshot = entries.values.toList()
    entries.clear()
    activity.runOnUiThread {
      for (entry in snapshot) {
        destroyWebViewOnUiThread(entry.webView)
      }
      overlayContainer?.let { container ->
        (container.parent as? ViewGroup)?.removeView(container)
      }
      overlayContainer = null
    }
  }

  private fun destroyWebViewOnUiThread(wv: WebView) {
    try {
      wv.stopLoading()
      wv.removeJavascriptInterface(BRIDGE_INTERFACE_NAME)
      wv.webChromeClient = null
      wv.webViewClient = WebViewClient()
      (wv.parent as? ViewGroup)?.removeView(wv)
      wv.removeAllViews()
      wv.destroy()
    } catch (t: Throwable) {
      Log.w(TAG, "destroyWebView failed: ${t.message}")
    }
  }

  private fun startDownloadAsync(
    pageId: String,
    dlUrl: String?,
    userAgent: String?,
    contentDisposition: String?,
    mimetype: String?,
  ) {
    val rawUrl = dlUrl?.trim().orEmpty()
    val parsedUri = try { Uri.parse(rawUrl) } catch (_: Throwable) { null }
    if (!isAllowedPageUrl(parsedUri)) {
      Log.w(TAG, "ignored download from disallowed url=$rawUrl")
      return
    }
    val guessed = URLUtil.guessFileName(rawUrl, contentDisposition, mimetype)
    val safeName = sanitizeDownloadFilename(guessed)
    val downloadId = "dl_${UUID.randomUUID().toString().replace("-", "").take(12)}"
    val dir = File(activity.filesDir, "page-downloads/$pageId")
    val outFile = File(dir, "${System.currentTimeMillis()}-$safeName")
    val cookies = try { CookieManager.getInstance().getCookie(rawUrl) } catch (_: Throwable) { null }

    downloadExecutor.execute {
      var totalBytes = 0L
      var ok = false
      try {
        dir.mkdirs()
        val conn = (URL(rawUrl).openConnection() as HttpURLConnection).apply {
          connectTimeout = 15_000
          readTimeout = 30_000
          instanceFollowRedirects = true
          if (!userAgent.isNullOrBlank()) setRequestProperty("User-Agent", userAgent)
          if (!cookies.isNullOrBlank()) setRequestProperty("Cookie", cookies)
        }
        try {
          val code = conn.responseCode
          if (code in 200..299) {
            conn.inputStream.use { input ->
              FileOutputStream(outFile).use { output ->
                val buf = ByteArray(16 * 1024)
                while (true) {
                  val n = input.read(buf)
                  if (n <= 0) break
                  totalBytes += n
                  if (totalBytes > MAX_DOWNLOAD_BYTES) {
                    throw IllegalStateException("download exceeds 50 MiB limit")
                  }
                  output.write(buf, 0, n)
                }
              }
            }
            ok = true
          }
        } finally {
          conn.disconnect()
        }
      } catch (t: Throwable) {
        Log.w(TAG, "page download failed pageId=$pageId url=$rawUrl: ${t.message}")
        try { outFile.delete() } catch (_: Throwable) {}
      }
      try {
        nativePageDownloadFinished(
          pageId = pageId,
          id = downloadId,
          filename = safeName,
          path = outFile.absolutePath,
          url = rawUrl,
          sizeBytes = totalBytes,
          success = ok,
        )
      } catch (t: Throwable) {
        Log.w(TAG, "nativePageDownloadFinished failed: ${t.message}")
      }
    }
  }

  private inner class AndroidPageBridge(private val pageId: String) {
    @JavascriptInterface
    fun post(payloadJson: String?) {
      if (payloadJson.isNullOrEmpty()) return
      try {
        nativePageBridgeReport(pageId, payloadJson)
      } catch (t: Throwable) {
        Log.w(TAG, "nativePageBridgeReport failed pageId=$pageId: ${t.message}")
      }
    }
  }
}
