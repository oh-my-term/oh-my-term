package com.ohmyterm.mobile

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.util.Log
import androidx.security.crypto.EncryptedSharedPreferences
import androidx.security.crypto.MasterKey
import java.security.KeyStore
import javax.crypto.AEADBadTagException

object Storage {
    private const val TAG = "OhMyTermStorage"
    private const val SECURE_PREFS_NAME = "omt-mobile-secure"
    private const val RUNTIME_PREFS_NAME = "omt-mobile-runtime"
    private const val NOTICE_KEY = "storage_notice"

    @Volatile
    private var prefs: android.content.SharedPreferences? = null
    @Volatile
    private var appContext: Context? = null
    private val initLock = Any()

    internal fun isRecoverableStorageFailure(error: Throwable): Boolean {
        var current: Throwable? = error
        while (current != null) {
            if (current is AEADBadTagException || current is KeyPermanentlyInvalidatedException) {
                return true
            }
            val className = current.javaClass.name
            if (className == "android.security.keystore.KeyPermanentlyInvalidatedException") {
                return true
            }
            val message = current.message?.lowercase().orEmpty()
            if (
                "aeadbadtagexception" in className.lowercase() ||
                "decryption failed" in message ||
                "signature/mac verification failed" in message ||
                "mac check in gcm failed" in message ||
                "key permanently invalidated" in message
            ) {
                return true
            }
            current = current.cause
        }
        return false
    }

    private fun runtimePrefs(ctx: Context): SharedPreferences =
        ctx.applicationContext.getSharedPreferences(RUNTIME_PREFS_NAME, Context.MODE_PRIVATE)

    private fun createEncryptedPrefs(ctx: Context): SharedPreferences {
        val masterKey = MasterKey.Builder(ctx)
            .setKeyScheme(MasterKey.KeyScheme.AES256_GCM)
            .build()
        return EncryptedSharedPreferences.create(
            ctx,
            SECURE_PREFS_NAME,
            masterKey,
            EncryptedSharedPreferences.PrefKeyEncryptionScheme.AES256_SIV,
            EncryptedSharedPreferences.PrefValueEncryptionScheme.AES256_GCM,
        )
    }

    private fun resetSecureStorage(ctx: Context) {
        prefs = null
        runCatching {
            KeyStore.getInstance("AndroidKeyStore").apply {
                load(null)
                deleteEntry(MasterKey.DEFAULT_MASTER_KEY_ALIAS)
            }
        }.onFailure {
            Log.w(TAG, "failed to delete master key alias during recovery", it)
        }
        val app = ctx.applicationContext
        if (!app.deleteSharedPreferences(SECURE_PREFS_NAME)) {
            val sharedPrefsDir = app.applicationInfo.dataDir + "/shared_prefs"
            arrayOf(
                "$SECURE_PREFS_NAME.xml",
                "$SECURE_PREFS_NAME.preferences_pb",
            ).forEach { fileName ->
                runCatching {
                    java.io.File(sharedPrefsDir, fileName).delete()
                }
            }
        }
    }

    @JvmStatic
    fun init(ctx: Context) {
        if (prefs != null) return
        synchronized(initLock) {
            if (prefs != null) return
            val app = ctx.applicationContext
            appContext = app
            try {
                prefs = createEncryptedPrefs(app)
            } catch (error: Throwable) {
                if (!isRecoverableStorageFailure(error)) {
                    // The Rust side only sees "Java exception was thrown";
                    // log the real stack here so field reports are diagnosable.
                    Log.e(TAG, "secure storage init failed", error)
                    throw error
                }
                Log.w(TAG, "secure storage became unreadable; resetting local encrypted state", error)
                resetSecureStorage(app)
                prefs = createEncryptedPrefs(app)
                runtimePrefs(app).edit().putString(NOTICE_KEY, "secure_storage_reset").apply()
            }
        }
    }

    private fun prefsOrThrow(): android.content.SharedPreferences =
        prefs ?: throw IllegalStateException("Storage.init not called")

    @JvmStatic
    fun setSecret(key: String, value: ByteArray) {
        val ok = prefsOrThrow().edit()
            .putString(key, android.util.Base64.encodeToString(value, android.util.Base64.NO_WRAP))
            .commit()
        if (!ok) {
            throw java.io.IOException("EncryptedSharedPreferences commit failed for key")
        }
    }

    @JvmStatic
    fun getSecret(key: String): ByteArray? {
        val s = prefsOrThrow().getString(key, null) ?: return null
        return android.util.Base64.decode(s, android.util.Base64.NO_WRAP)
    }

    @JvmStatic
    fun removeSecret(key: String) {
        val ok = prefsOrThrow().edit().remove(key).commit()
        if (!ok) {
            throw java.io.IOException("EncryptedSharedPreferences remove commit failed")
        }
    }

    @JvmStatic
    fun hasKey(key: String): Boolean = prefsOrThrow().contains(key)

    @JvmStatic
    fun consumeNotice(): String? {
        val app = appContext ?: return null
        val prefs = runtimePrefs(app)
        val value = prefs.getString(NOTICE_KEY, null)
        if (value != null) {
            prefs.edit().remove(NOTICE_KEY).apply()
        }
        return value
    }
}
