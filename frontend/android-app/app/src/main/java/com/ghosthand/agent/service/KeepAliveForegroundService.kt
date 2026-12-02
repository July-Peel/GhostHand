package com.ghosthand.agent.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.IBinder
import android.provider.Settings
import androidx.core.content.ContextCompat
import com.ghosthand.agent.MainActivity
import com.ghosthand.agent.ipc.HelperSession
import com.ghosthand.agent.ipc.string
import kotlinx.serialization.json.JsonObject

class KeepAliveForegroundService : Service() {
    private var session: HelperSession? = null
    private val screenChanges = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            session?.reportScreenChange()
        }
    }
    private val manager by lazy { requireNotNull(getSystemService(NotificationManager::class.java)) }

    override fun onCreate() {
        super.onCreate()
        manager.createNotificationChannel(NotificationChannel(CHANNEL, "GhostHand 执行器", NotificationManager.IMPORTANCE_LOW))
        startForeground(NOTIFICATION, notification(null))
        session = HelperSession(this) { task ->
            manager.notify(NOTIFICATION, notification(task))
        }
        ContextCompat.registerReceiver(this, screenChanges, IntentFilter().apply {
            addAction(Intent.ACTION_SCREEN_ON)
            addAction(Intent.ACTION_SCREEN_OFF)
            addAction(Intent.ACTION_USER_PRESENT)
        }, ContextCompat.RECEIVER_NOT_EXPORTED)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            "pause" -> session?.control("pause")
            "resume" -> session?.control("resume")
            "cancel" -> session?.control("cancel")
        }
        if (!accessibilityEnabled(this)) {
            stopSelf(startId)
            return START_NOT_STICKY
        }
        return START_STICKY
    }

    private fun notification(task: JsonObject?): Notification {
        val content = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        return Notification.Builder(this, CHANNEL)
            .setContentTitle(if (task == null) "GhostHand 执行器" else "GhostHand AI 任务")
            .setContentText(task?.string("step_name")?.ifBlank { task.string("title") } ?: "等待已配对的 Core")
            .setSmallIcon(android.R.drawable.ic_menu_manage)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(content)
            .apply {
                if (task != null && task.string("state") != "cancelling") {
                    val paused = task.string("state") == "paused"
                    addAction(action(if (paused) "resume" else "pause", if (paused) "继续" else "暂停", 1))
                    addAction(action("cancel", "终止", 2))
                }
            }
            .build()
    }

    private fun action(name: String, label: String, code: Int): Notification.Action {
        val intent = Intent(this, KeepAliveForegroundService::class.java).setAction(name)
        val pending = PendingIntent.getService(this, code, intent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        return Notification.Action.Builder(null, label, pending).build()
    }

    override fun onDestroy() {
        unregisterReceiver(screenChanges)
        session?.close()
        session = null
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    companion object {
        private const val CHANNEL = "ghosthand-executor"
        private const val NOTIFICATION = 100

        internal fun accessibilityEnabled(context: Context): Boolean {
            if (Settings.Secure.getInt(context.contentResolver, Settings.Secure.ACCESSIBILITY_ENABLED, 0) != 1) return false
            val expected = ComponentName(context, GhostHandAccessibilityService::class.java)
            val enabled = Settings.Secure.getString(context.contentResolver, Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES)
            return enabled.orEmpty().split(':').any { ComponentName.unflattenFromString(it) == expected }
        }

        fun start(context: Context) {
            if (!accessibilityEnabled(context)) return
            runCatching {
                ContextCompat.startForegroundService(context, Intent(context, KeepAliveForegroundService::class.java))
            }
        }
    }
}
