package com.ghosthand.agent.service

import android.app.Notification
import android.app.ForegroundServiceStartNotAllowedException
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.res.Configuration
import android.os.IBinder
import android.os.Build
import android.provider.Settings
import androidx.core.content.ContextCompat
import androidx.core.app.ServiceCompat
import android.content.pm.ServiceInfo
import com.ghosthand.agent.tools.MediaBadge
import com.ghosthand.agent.MainActivity
import com.ghosthand.agent.RateLimitedLog
import com.ghosthand.agent.ipc.HelperSession
import com.ghosthand.agent.ipc.string
import kotlinx.serialization.json.JsonObject

class KeepAliveForegroundService : Service() {
    private var session: HelperSession? = null
    private var taskBadge: JsonObject? = null
    private var mediaBadge: MediaBadge? = null
    private var foregroundType = 0
    private var mediaPromotionDenied = false
    private val screenChanges = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            session?.reportScreenChange()
        }
    }
    private val manager by lazy { requireNotNull(getSystemService(NotificationManager::class.java)) }

    override fun onCreate() {
        super.onCreate()
        manager.createNotificationChannel(NotificationChannel(CHANNEL, "GhostHand 执行器", NotificationManager.IMPORTANCE_LOW))
        updateForeground()
        session = HelperSession(this, { task ->
            taskBadge = task
            updateForeground()
        }, { media ->
            mediaBadge = media
            updateForeground()
        })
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
            "audio.toggle" -> session?.audioControl("toggle")
            "audio.stop" -> session?.audioControl("stop")
            else -> session?.reportScreenChange()
        }
        return START_STICKY
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        session?.windowConfigurationChanged()
    }

    private fun updateForeground() {
        val media = mediaBadge
        if (media == null) mediaPromotionDenied = false
        val specialUse = ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
        val type = specialUse or
            (if (media != null && !mediaPromotionDenied) ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK else 0)
        val display = if (media == null) notification(taskBadge) else mediaNotification(media)
        if (foregroundType != type) {
            try {
                ServiceCompat.startForeground(this, NOTIFICATION, display, type)
                foregroundType = type
            } catch (failure: RuntimeException) {
                if (Build.VERSION.SDK_INT < 31 || failure !is ForegroundServiceStartNotAllowedException ||
                    foregroundType != specialUse || type == specialUse) throw failure
                mediaPromotionDenied = true
                log.warn("系统拒绝升级媒体播放前台服务类型", failure)
                manager.notify(NOTIFICATION, display)
            }
        } else manager.notify(NOTIFICATION, display)
        val task = taskBadge
        if (media != null && task != null) manager.notify(TASK_NOTIFICATION, notification(task))
        else manager.cancel(TASK_NOTIFICATION)
    }

    private fun mediaNotification(media: MediaBadge): Notification = Notification.Builder(this, CHANNEL)
        .setContentTitle(media.title)
        .setContentText(media.subtitle)
        .setSmallIcon(android.R.drawable.ic_media_play)
        .setVisibility(Notification.VISIBILITY_PUBLIC)
        .setOngoing(!media.paused)
        .setOnlyAlertOnce(true)
        .setStyle(Notification.MediaStyle().setMediaSession(media.token).setShowActionsInCompactView(0, 1))
        .addAction(action("audio.toggle", if (media.paused) "继续" else "暂停", 11))
        .addAction(action("audio.stop", "停止", 12))
        .build()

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
        manager.cancel(TASK_NOTIFICATION)
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    companion object {
        private const val CHANNEL = "ghosthand-executor"
        private const val NOTIFICATION = 100
        private const val TASK_NOTIFICATION = 101
        private val log = RateLimitedLog("GhostHandForeground")

        internal fun accessibilityEnabled(context: Context): Boolean {
            if (Settings.Secure.getInt(context.contentResolver, Settings.Secure.ACCESSIBILITY_ENABLED, 0) != 1) return false
            val expected = ComponentName(context, GhostHandAccessibilityService::class.java)
            val enabled = Settings.Secure.getString(context.contentResolver, Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES)
            return enabled.orEmpty().split(':').any { ComponentName.unflattenFromString(it) == expected }
        }

        fun start(context: Context) {
            try {
                ContextCompat.startForegroundService(context, Intent(context, KeepAliveForegroundService::class.java))
            } catch (failure: RuntimeException) {
                log.warn("无法启动执行器前台服务", failure)
            }
        }
    }
}
