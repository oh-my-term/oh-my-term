package com.ohmyterm.mobile

import android.app.Application

class CrashGuardApplication : Application() {
  override fun onCreate() {
    super.onCreate()
    CrashGuard.install(this)
  }
}
