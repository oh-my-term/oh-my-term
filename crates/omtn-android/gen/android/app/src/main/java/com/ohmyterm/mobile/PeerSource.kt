package com.ohmyterm.mobile

import android.content.Context
import android.content.Intent
import android.app.Activity
import android.app.AlertDialog
import android.net.Uri
import android.net.wifi.WifiManager
import android.provider.OpenableColumns
import android.widget.CheckBox
import android.widget.FrameLayout
import androidx.core.content.FileProvider
import java.io.File
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit

/**
 * Peer-transfer file source (gitea #19 Phase 3).
 *
 * The system picker returns a `content://` URI; the Rust send path needs a
 * real file, so copy the picked bytes into the app cache first. Only the
 * user-picked URI is read, into a private cache directory — no broad storage
 * permission is requested.
 */
object PeerSource {
    private var multicastLock: WifiManager.MulticastLock? = null

    @JvmStatic
    fun openReceived(context: Context, path: String, mime: String): Boolean = runCatching {
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", File(path))
        context.startActivity(Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK))
    }.isSuccess

    @JvmStatic
    fun confirmReceive(context: Context, title: String, message: String, accept: String, cancel: String, remember: String): Int {
        val activity = context as? Activity ?: return 0
        val decision = ArrayBlockingQueue<Int>(1)
        var dialog: AlertDialog? = null
        activity.runOnUiThread {
            if (activity.isFinishing || activity.isDestroyed) {
                decision.offer(0)
                return@runOnUiThread
            }
            val checkbox = CheckBox(activity).apply { text = remember }
            val container = FrameLayout(activity).apply {
                val padding = (20 * resources.displayMetrics.density).toInt()
                setPadding(padding, 0, padding, 0)
                addView(checkbox)
            }
            dialog = AlertDialog.Builder(activity)
                .setTitle(title).setMessage(message).setView(container)
                .setPositiveButton(accept) { _, _ -> decision.offer(if (checkbox.isChecked) 2 else 1) }
                .setNegativeButton(cancel) { _, _ -> decision.offer(0) }
                .create().apply {
                    setOnDismissListener { decision.offer(0) }
                    show()
                }
        }
        return decision.poll(5, TimeUnit.MINUTES) ?: run {
            activity.runOnUiThread { dialog?.dismiss() }
            0
        }
    }

    /**
     * mDNS receive path. Android's Wi-Fi driver filters multicast frames for
     * apps that do not hold a MulticastLock, so browsing without it returns
     * an empty LAN even though unicast connects work. Held only while LAN
     * discovery is active (peer_discovery start/stop).
     */
    @JvmStatic
    @Synchronized
    fun setMulticastEnabled(context: Context, enabled: Boolean) {
        if (enabled) {
            if (multicastLock?.isHeld == true) return
            val wifi = context.applicationContext
                .getSystemService(Context.WIFI_SERVICE) as? WifiManager ?: return
            multicastLock = wifi.createMulticastLock("omt-peer-mdns").apply {
                setReferenceCounted(false)
                acquire()
            }
        } else {
            multicastLock?.let { if (it.isHeld) it.release() }
            multicastLock = null
        }
    }

    @JvmStatic
    fun copyToCache(context: Context, uriString: String): String {
        val uri = Uri.parse(uriString)
        val name = displayName(context, uri) ?: "peer-send.bin"
        val safe = name
            .replace('/', '_')
            .replace('\\', '_')
            .replace("\u0000", "")
            .ifEmpty { "peer-send.bin" }
        // One directory per pick: two documents with the same display name
        // (the common "report.pdf" case) must never overwrite each other —
        // the queued first file would otherwise send the second file's bytes
        // under the first confirmation. The file keeps its display name, so
        // the receiver still sees the real filename.
        val root = File(context.cacheDir, "peer-send")
        val dir = File(root, java.util.UUID.randomUUID().toString())
        if (!dir.exists() && !dir.mkdirs()) {
            throw IllegalStateException("cannot create peer cache directory")
        }
        pruneOldPicks(root)
        val target = File(dir, safe)
        context.contentResolver.openInputStream(uri).use { input ->
            requireNotNull(input) { "cannot open the picked file" }
            target.outputStream().use { output -> input.copyTo(output) }
        }
        return target.absolutePath
    }

    /**
     * Peer picks are copied for one send and never deleted by the Rust side
     * (the send path only reads the file). Keep the cache bounded: anything
     * older than a day cannot belong to a pending confirmation.
     */
    private fun pruneOldPicks(root: File) {
        val cutoff = System.currentTimeMillis() - 24 * 60 * 60 * 1000L
        runCatching {
            root.listFiles()?.forEach { entry ->
                if (entry.lastModified() < cutoff) entry.deleteRecursively()
            }
        }
    }

    private fun displayName(context: Context, uri: Uri): String? {
        if (uri.scheme != "content") return uri.lastPathSegment
        return try {
            context.contentResolver.query(
                uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null
            )?.use { cursor ->
                if (cursor.moveToFirst()) cursor.getString(0) else null
            }
        } catch (_: Exception) {
            null
        }
    }
}
