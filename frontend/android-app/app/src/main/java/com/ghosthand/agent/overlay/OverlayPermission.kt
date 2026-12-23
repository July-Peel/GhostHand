package com.ghosthand.agent.overlay

import android.content.Context
import android.provider.Settings
import com.ghosthand.agent.ipc.AndroidOpsHandlers
import com.topjohnwu.superuser.Shell
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

internal object OverlayPermission {
    private val lock = Mutex()

    // One automatic attempt per installation. A later manual revocation stays in effect.
    suspend fun ensure(context: Context, manual: Boolean = false): Boolean = withContext(Dispatchers.IO) {
        lock.withLock {
            val prefs = context.createDeviceProtectedStorageContext()
                .getSharedPreferences("overlay", Context.MODE_PRIVATE)
            val allowed = Settings.canDrawOverlays(context)
            if (!manual && prefs.getBoolean("checked", false)) return@withLock allowed
            if (!allowed && !AndroidOpsHandlers.rootAvailable(forceRefresh = true)) return@withLock false
            prefs.edit().putBoolean("checked", true).apply()
            if (allowed) return@withLock true
            val command = "appops set --user current ${context.packageName} SYSTEM_ALERT_WINDOW allow"
            runCatching { Shell.cmd(command).exec() }
            repeat(4) {
                if (Settings.canDrawOverlays(context)) return@withLock true
                delay(125)
            }
            Settings.canDrawOverlays(context)
        }
    }
}
