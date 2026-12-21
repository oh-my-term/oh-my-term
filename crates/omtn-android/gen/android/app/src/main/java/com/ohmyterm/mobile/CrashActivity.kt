package com.ohmyterm.mobile

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.util.TypedValue
import android.view.Gravity
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity

class CrashActivity : AppCompatActivity() {
  companion object {
    const val EXTRA_CRASH_REPORT = "omt.nativeCrashReport"
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    val crashReport = intent.getStringExtra(EXTRA_CRASH_REPORT)
      ?: CrashGuard.consumePendingReport(this)
      ?: getString(R.string.crash_activity_fallback_report)

    title = getString(R.string.crash_activity_title)
    setContentView(buildContent(crashReport))
  }

  private fun buildContent(crashReport: String): ScrollView {
    val padding = 20.dp()

    val container = LinearLayout(this).apply {
      orientation = LinearLayout.VERTICAL
      gravity = Gravity.START
      setPadding(padding, padding, padding, padding)
    }

    container.addView(TextView(this).apply {
      text = getString(R.string.crash_activity_title)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 22f)
    })
    container.addView(TextView(this).apply {
      text = getString(R.string.crash_activity_summary)
      setPadding(0, 12.dp(), 0, 16.dp())
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
    })
    container.addView(Button(this).apply {
      text = getString(R.string.crash_activity_copy)
      setOnClickListener { copyReportToClipboard(crashReport) }
    })
    container.addView(Button(this).apply {
      text = getString(R.string.crash_activity_restart)
      setOnClickListener { relaunchApp() }
    })
    container.addView(TextView(this).apply {
      text = crashReport
      setPadding(0, 16.dp(), 0, 0)
      setTextIsSelectable(true)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
      typeface = android.graphics.Typeface.MONOSPACE
    })

    return ScrollView(this).apply { addView(container) }
  }

  private fun copyReportToClipboard(crashReport: String) {
    val clipboard = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
    clipboard.setPrimaryClip(ClipData.newPlainText("Oh My Term native crash", crashReport))
    Toast.makeText(this, getString(R.string.crash_activity_copied), Toast.LENGTH_SHORT).show()
  }

  private fun relaunchApp() {
    CrashGuard.clearPendingReport(this)
    val launchIntent = (packageManager.getLaunchIntentForPackage(packageName)
      ?: Intent(this, MainActivity::class.java)).apply {
      action = Intent.ACTION_MAIN
      addCategory(Intent.CATEGORY_LAUNCHER)
      addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
    }
    startActivity(launchIntent)
    finish()
  }

  private fun Int.dp(): Int {
    return TypedValue.applyDimension(
      TypedValue.COMPLEX_UNIT_DIP,
      this.toFloat(),
      resources.displayMetrics,
    ).toInt()
  }
}
