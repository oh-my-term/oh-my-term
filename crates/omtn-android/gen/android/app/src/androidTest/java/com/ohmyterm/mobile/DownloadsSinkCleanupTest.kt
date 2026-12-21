package com.ohmyterm.mobile

import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.provider.MediaStore
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

/**
 * #239 R8 verification for [DownloadsSink.cleanupOrphansLocked] on real
 * MediaStore (API 29+ semantics, device/emulator required):
 *
 *  - a crashed run's leftover IS_PENDING=1 row IS swept by the next open();
 *  - already-committed rows (IS_PENDING=0) are NEVER swept, no matter how
 *    many saves happen after them (the original audit concern);
 *  - the sweep's pending visibility comes from setIncludePending (the fixed
 *    regression: without it the sweep silently matched nothing);
 *  - the sweep bails out while a live handle is open, so concurrent
 *    downloads never sweep each other.
 *
 * Runs inside the app process (connectedAndroidTest), so rows inserted here
 * have owner=com.ohmyterm.mobile and are the only rows the sweep may touch.
 */
@RunWith(AndroidJUnit4::class)
class DownloadsSinkCleanupTest {

    private lateinit var context: Context
    private val names = mutableListOf<String>()

    @Before
    fun setUp() {
        context = InstrumentationRegistry.getInstrumentation().targetContext
        DownloadsSink.init(context)
    }

    @After
    fun tearDown() {
        val resolver = context.contentResolver
        for (name in names) {
            val query = MediaStore.setIncludePending(
                MediaStore.Downloads.EXTERNAL_CONTENT_URI)
            resolver.query(
                query,
                arrayOf(MediaStore.MediaColumns._ID),
                "${MediaStore.MediaColumns.DISPLAY_NAME} = ?",
                arrayOf(name),
                null,
            )?.use { c ->
                while (c.moveToNext()) {
                    runCatching {
                        resolver.delete(
                            ContentUris.withAppendedId(
                                MediaStore.Downloads.EXTERNAL_CONTENT_URI,
                                c.getLong(0)),
                            null, null)
                    }
                }
            }
        }
    }

    private fun track(name: String): String {
        names.add(name)
        return name
    }

    private fun insertRow(displayName: String, pending: Boolean): Uri {
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, displayName)
            put(MediaStore.MediaColumns.MIME_TYPE, "application/octet-stream")
            put(MediaStore.MediaColumns.RELATIVE_PATH, "Download")
            put(MediaStore.MediaColumns.IS_PENDING, if (pending) 1 else 0)
        }
        val uri = context.contentResolver.insert(
            MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
        assertNotNull("insert failed for $displayName", uri)
        return uri!!
    }

    /** Pending flag of a row by display name (pending rows included); null if gone. */
    private fun pendingFlag(displayName: String): Int? {
        val query = MediaStore.setIncludePending(
            MediaStore.Downloads.EXTERNAL_CONTENT_URI)
        context.contentResolver.query(
            query,
            arrayOf(MediaStore.MediaColumns.IS_PENDING),
            "${MediaStore.MediaColumns.DISPLAY_NAME} = ?",
            arrayOf(displayName),
            null,
        )?.use { c ->
            if (c.moveToFirst()) return c.getInt(0)
        }
        return null
    }

    @Test
    fun sweepDeletesLeftoverPendingRow_andKeepsCommittedRows() {
        val leftover = track("r8-leftover-pending.bin")
        val committed = track("r8-committed.bin")
        val committedUri = insertRow(leftover, pending = true)
        val cUri = insertRow(committed, pending = true)
        // Flip one row to IS_PENDING=0, simulating a finished download from
        // an earlier run; leave the other as a crashed run's leftover.
        // A pending row with zero bytes can fail to publish on some
        // MediaStore builds — write a byte through an OutputStream first so
        // the committed row is a realistic published download.
        context.contentResolver.openOutputStream(cUri)!!.use { it.write(1) }
        val updated = context.contentResolver.update(
            cUri,
            ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) },
            null, null,
        )
        assertEquals("publish update must affect exactly 1 row", 1, updated)
        assertEquals(1, pendingFlag(leftover))
        assertEquals(
            "committed row must stay visible after publish (name=" + committed + ")",
            0, pendingFlag(committed))

        // The next open() after a "crash" (in-memory map empty) runs the
        // orphan sweep. Write+close so our own download commits normally.
        val fresh = track("r8-new-download.bin")
        DownloadsSink.open("r8-handle", fresh, "application/octet-stream")
        DownloadsSink.write("r8-handle", byteArrayOf(1, 2, 3))
        DownloadsSink.close("r8-handle", ok = true)

        assertEquals(
            "leftover IS_PENDING=1 row must be swept by the next open()",
            null, pendingFlag(leftover))
        assertEquals(
            "committed IS_PENDING=0 row must survive the sweep",
            0, pendingFlag(committed))
        assertEquals(
            "the new download must have committed normally",
            0, pendingFlag(fresh))
    }

    @Test
    fun sweepBailsWhileHandleOpen_andKeepsOtherPendingRows() {
        val committed = track("r8-committed-2.bin")
        val live = track("r8-live-pending.bin")
        // Open handle A first: its open() runs the sweep once (nothing to
        // sweep yet), and from here on the in-memory map is non-empty, so
        // any further open() must bail out instead of sweeping.
        val fresh = track("r8-new-download-2.bin")
        DownloadsSink.open("r8-a", fresh, "application/octet-stream")
        // A zero-byte pending row cannot publish on some MediaStore builds
        // (the publish update silently drops the row) — give the download
        // a byte so close(ok=true) behaves like a real download.
        DownloadsSink.write("r8-a", byteArrayOf(7))
        // A foreign pending row (owner = this app, inserted outside the
        // sink) and a committed row must both survive while a handle is
        // open — the second open() must not sweep them.
        insertRow(committed, pending = false)
        insertRow(live, pending = true)
        try {
            DownloadsSink.open("r8-b", "r8-new-download-3.bin", "application/octet-stream")
            DownloadsSink.write("r8-b", byteArrayOf(4))
            DownloadsSink.close("r8-b", ok = true)
            track("r8-new-download-3.bin")
            assertEquals(
                "live pending row must survive the second open()",
                1, pendingFlag(live))
            assertEquals(
                "committed row must survive",
                0, pendingFlag(committed))
        } finally {
            DownloadsSink.close("r8-a", ok = true)
        }
        assertEquals(
            "live pending row must still be there after both handles closed",
            1, pendingFlag(live))
        assertEquals(
            "our download must commit normally",
            0, pendingFlag(fresh))
    }
}
