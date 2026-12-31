package com.ohmyterm.mobile

import android.app.DownloadManager
import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import java.io.OutputStream

/**
 * Bridge for the native APK download pipeline (omtn `apk-installer`
 * feature): commits an already signature-verified file into the system
 * Downloads collection via MediaStore.
 *
 * Lifecycle per download (driven from Rust, one handle each):
 *   open(handle, displayName) → write(handle, chunk)* → close(handle, ok)
 *
 * The entry is created IS_PENDING and only becomes visible in Downloads
 * when [close] commits it — a failed or cancelled write leaves nothing
 * behind. Requires API 29+ (RELATIVE_PATH / IS_PENDING); older devices
 * get an "Android 10+ ..." error and the omta page falls back to the
 * system browser.
 *
 * Reached only via JNI static calls from libomtn_android.so: every entry
 * point needs @JvmStatic (same as Storage), and the whole class stays in
 * proguard-rules.pro.
 */
object DownloadsSink {
    private const val TAG = "OhMyTermDownloadsSink"

    @Volatile
    private var appContext: Context? = null
    private val initLock = Any()
    private val pending = HashMap<String, PendingEntry>()

    private class PendingEntry(val uri: Uri, var stream: OutputStream?)

    @JvmStatic
    fun init(ctx: Context) {
        synchronized(initLock) {
            if (appContext == null) appContext = ctx.applicationContext
        }
    }

    private fun requireContext(): Context =
        appContext ?: throw IllegalStateException("DownloadsSink.init not called")

    @JvmStatic
    fun open(handle: String, displayName: String, mimeType: String): String {
        val ctx = requireContext()
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            throw IllegalStateException("Android 10+ required for the direct Downloads save")
        }
        synchronized(initLock) {
            if (pending.containsKey(handle)) {
                throw IllegalStateException("duplicate Downloads handle: $handle")
            }
            cleanupOrphansLocked(ctx)
            val values = ContentValues().apply {
                put(MediaStore.MediaColumns.DISPLAY_NAME, displayName)
                put(MediaStore.MediaColumns.MIME_TYPE, mimeType)
                put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
                put(MediaStore.MediaColumns.IS_PENDING, 1)
            }
            val uri = ctx.contentResolver.insert(
                MediaStore.Downloads.EXTERNAL_CONTENT_URI,
                values,
            ) ?: throw IllegalStateException("MediaStore refused the Downloads entry")
            pending[handle] = PendingEntry(uri, null)
            return uri.toString()
        }
    }

    @JvmStatic
    fun write(handle: String, chunk: ByteArray) {
        val entry = getEntryLocked(handle)
        val ctx = requireContext()
        try {
            val stream = entry.stream ?: ctx.contentResolver.openOutputStream(entry.uri, "w")
                ?.also { entry.stream = it }
                ?: throw IllegalStateException("Downloads entry output stream unavailable")
            synchronized(stream) { stream.write(chunk) }
        } catch (error: Throwable) {
            if (error is IllegalStateException) throw error
            throw IllegalStateException("write failed: ${error.message}", error)
        }
    }

    /**
     * Commit the entry (ok=true, becomes visible in Downloads) or delete it.
     *
     * The handle stays registered until a close SUCCEEDS, so a failed commit
     * can still be rolled back by the caller's follow-up close(handle, false)
     * instead of dying as "unknown handle". The stream is always flushed and
     * closed first: a stream error on commit deletes the pending row (never
     * publish a truncated download) before rethrowing.
     */
    @JvmStatic
    fun close(handle: String, ok: Boolean): String {
        val ctx = requireContext()
        val entry = getEntryLocked(handle)
        var streamError: Throwable? = null
        try {
            entry.stream?.flush()
        } catch (error: Throwable) {
            streamError = error
        }
        try {
            entry.stream?.close()
        } catch (error: Throwable) {
            if (streamError == null) streamError = error
        }
        val publish = ok && streamError == null
        try {
            if (publish) {
                val values = ContentValues().apply {
                    put(MediaStore.MediaColumns.IS_PENDING, 0)
                }
                ctx.contentResolver.update(entry.uri, values, null, null)
            } else {
                // Rollback — or the stream never produced a complete file,
                // so the pending row is dropped instead of published.
                ctx.contentResolver.delete(entry.uri, null, null)
            }
        } catch (error: Throwable) {
            // MediaStore refused: keep the handle registered so a retrying
            // close can finish the rollback; the next open()'s orphan sweep
            // also recovers any leftover pending row after a restart.
            throw IllegalStateException("close failed: ${error.message}", error)
        }
        synchronized(initLock) { pending.remove(handle) }
        if (streamError != null) {
            throw IllegalStateException("commit failed: ${streamError.message}", streamError)
        }
        if (!publish) return ""
        // MediaStore may have renamed the row on a display-name collision
        // ("shot.png" → "shot (1).png"): report the FINAL name so callers
        // can show/open the actual row instead of a stale query key.
        val projection = arrayOf(MediaStore.MediaColumns.DISPLAY_NAME)
        ctx.contentResolver.query(entry.uri, projection, null, null, null)?.use { reader ->
            if (reader.moveToFirst()) {
                return reader.getString(reader.getColumnIndexOrThrow(MediaStore.MediaColumns.DISPLAY_NAME))
            }
        }
        return entry.uri.lastPathSegment ?: ""
    }

    /**
     * Files tab save bridge (oh-my-term#30): open a COMMITTED Downloads row
     * with the system viewer. The save bridge passes the row URI it retained
     * from [open] — a display-name lookup after a collision rename could
     * resolve to a STALE file, so identity comes from the URI, not the name.
     */
    @JvmStatic
    fun openSaved(rowUri: String, mimeType: String) {
        val ctx = requireContext()
        val intent = Intent(Intent.ACTION_VIEW)
            .setDataAndType(Uri.parse(rowUri), mimeType)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        ctx.startActivity(intent)
    }

    /** Files tab save bridge: check whether a committed MediaStore Downloads row still exists. */
    @JvmStatic
    fun savedExists(rowUri: String): Boolean {
        val ctx = requireContext()
        return try {
            ctx.contentResolver.openAssetFileDescriptor(Uri.parse(rowUri), "r")?.use { true } ?: false
        } catch (_: Throwable) {
            false
        }
    }

    /** Files tab save bridge: jump to the system Downloads collection. */
    @JvmStatic
    fun openDownloads() {
        val ctx = requireContext()
        val intent = Intent(DownloadManager.ACTION_VIEW_DOWNLOADS)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        ctx.startActivity(intent)
    }

    @JvmStatic
    @Suppress("DEPRECATION")
    fun localDownloadPath(name: String): String =
        java.io.File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), name).absolutePath

    private fun getEntryLocked(handle: String): PendingEntry =
        synchronized(initLock) { pending[handle] }
            ?: throw IllegalStateException("unknown Downloads handle: $handle")

    /**
     * Pending entries are this app's own rows; leftovers mean a crashed run.
     * The sweep must match ONLY rows still IS_PENDING=1: on Q+ scoped storage
     * this app only ever sees its own Downloads contributions, and anything
     * it has already committed (IS_PENDING=0) is a finished user-facing
     * download that must survive later saves.
     *
     * #239 R8 (review round 2): MediaStore queries EXCLUDE pending rows by
     * default, so the bare `IS_PENDING = 1` selection matched nothing and
     * the sweep silently never cleaned a crashed download's leftover. The
     * query must therefore opt INTO pending visibility — [MediaStore.setIncludePending]
     * (API 29+, matching the [open] guard that throws below Q) — and the
     * selection stays an explicit SQL predicate so MATCH_INCLUDE-style
     * un-hiding alone can never widen the sweep to finished downloads.
     */
    private fun cleanupOrphansLocked(ctx: Context) {
        if (pending.isNotEmpty()) return
        try {
            // setIncludePending is API 29+; cleanup is only ever called from
            // [open], which rejects below Q first.
            val query = MediaStore.setIncludePending(MediaStore.Downloads.EXTERNAL_CONTENT_URI)
            val projection = arrayOf(MediaStore.MediaColumns._ID)
            val cursor = ctx.contentResolver.query(
                query,
                projection,
                "${MediaStore.MediaColumns.IS_PENDING} = 1",
                null,
                null,
            )
            cursor?.use { reader ->
                val idColumn = reader.getColumnIndexOrThrow(MediaStore.MediaColumns._ID)
                while (reader.moveToNext()) {
                    val uri = Uri.withAppendedPath(query, reader.getLong(idColumn).toString())
                    ctx.contentResolver.delete(uri, null, null)
                }
            }
        } catch (error: Throwable) {
            android.util.Log.w(TAG, "orphan sweep failed: ${error.message}")
        }
    }
}
