package com.ghosthand.agent

import android.os.SystemClock
import android.util.Log

internal class RateLimitedLog(private val tag: String) {
    private var lastWarning = -30_000L

    @Synchronized
    fun warn(message: String, failure: Throwable) {
        val now = SystemClock.elapsedRealtime()
        if (now - lastWarning < 30_000L) return
        lastWarning = now
        Log.w(tag, message, failure)
    }
}
