package com.ohmyterm.mobile

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Process
import android.util.Log
import java.io.PrintWriter
import java.io.StringWriter
import java.time.Instant
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.system.exitProcess

object CrashGuard {
  private const val TAG = "CrashGuard"
  private const val PREFS_NAME = "omt_native_crash_guard"
  private const val KEY_PENDING_REPORT = "pending_report"

  @Volatile
  private var installed = false

  private val showingCrashActivity = AtomicBoolean(false)

  @Synchronized
  fun install(context: Context) {
    if (installed) return
    val appContext = context.applicationContext
    val previous = Thread.getDefaultUncaughtExceptionHandler()
    Thread.setDefaultUncaughtExceptionHandler(
      GuardingUncaughtExceptionHandler(appContext, previous)
    )
    installed = true
  }

  fun showPendingCrashIfPresent(activity: Activity): Boolean {
    val report = consumePendingReport(activity) ?: return false
    showCrashActivity(activity, report, persist = false)
    return true
  }

  fun runOrShowFatalNativeError(
    activity: Activity,
    stage: String,
    block: () -> Unit,
  ) {
    try {
      block()
    } catch (error: Throwable) {
      showCrashActivity(activity, buildReport(activity, stage, Thread.currentThread().name, error), persist = true)
    }
  }

  fun <T> runOrShowFatalNativeError(
    activity: Activity,
    stage: String,
    fallback: T,
    block: () -> T,
  ): T {
    return try {
      block()
    } catch (error: Throwable) {
      showCrashActivity(activity, buildReport(activity, stage, Thread.currentThread().name, error), persist = true)
      fallback
    }
  }

  fun consumePendingReport(context: Context): String? {
    val prefs = context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    val report = prefs.getString(KEY_PENDING_REPORT, null) ?: return null
    prefs.edit().remove(KEY_PENDING_REPORT).commit()
    return report
  }

  fun clearPendingReport(context: Context) {
    context.applicationContext
      .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
      .edit()
      .remove(KEY_PENDING_REPORT)
      .commit()
  }

  private fun persistPendingReport(context: Context, report: String) {
    context.applicationContext
      .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
      .edit()
      .putString(KEY_PENDING_REPORT, report)
      .commit()
  }

  private fun buildReport(
    context: Context,
    stage: String,
    threadName: String,
    error: Throwable,
  ): String {
    val stack = StringWriter().also { writer ->
      error.printStackTrace(PrintWriter(writer))
    }.toString().trimEnd()

    return buildString {
      appendLine("Oh My Term Android native crash")
      appendLine("version: ${BuildConfig.VERSION_NAME}")
      appendLine("stage: $stage")
      appendLine("thread: $threadName")
      appendLine("time: ${Instant.ofEpochMilli(System.currentTimeMillis())}")
      appendLine("android: ${Build.VERSION.RELEASE} (SDK ${Build.VERSION.SDK_INT})")
      appendLine("device: ${Build.MANUFACTURER} ${Build.MODEL}")
      appendLine("package: ${context.packageName}")
      appendLine()
      append(stack)
    }
  }

  fun showCrashActivity(context: Context, report: String, persist: Boolean = true) {
    if (persist) {
      persistPendingReport(context, report)
    }
    if (!showingCrashActivity.compareAndSet(false, true)) return
    val launchIntent = Intent(context, CrashActivity::class.java).apply {
      putExtra(CrashActivity.EXTRA_CRASH_REPORT, report)
      addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
    }
    try {
      context.startActivity(launchIntent)
      if (context is Activity) {
        context.finish()
      }
    } catch (launchError: Throwable) {
      Log.e(TAG, "Failed to show crash activity", launchError)
    } finally {
      showingCrashActivity.set(false)
    }
  }

  private class GuardingUncaughtExceptionHandler(
    private val context: Context,
    private val previous: Thread.UncaughtExceptionHandler?,
  ) : Thread.UncaughtExceptionHandler {
    override fun uncaughtException(thread: Thread, error: Throwable) {
      val report = buildReport(context, "uncaught:${thread.name}", thread.name, error)
      persistPendingReport(context, report)
      showCrashActivity(context, report, persist = false)
      try {
        Thread.sleep(200)
      } catch (_: InterruptedException) {
      }
      if (previous != null && previous !== this) {
        previous.uncaughtException(thread, error)
        return
      }
      Process.killProcess(Process.myPid())
      exitProcess(10)
    }
  }
}
