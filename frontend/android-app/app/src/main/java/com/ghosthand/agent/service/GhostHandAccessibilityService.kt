package com.ghosthand.agent.service

import android.accessibilityservice.AccessibilityService
import android.content.Intent
import android.view.accessibility.AccessibilityEvent
import com.ghosthand.agent.ghostHand
import com.ghosthand.agent.overlay.TaskMarqueeOverlay
import com.ghosthand.agent.tools.AndroidToolsDispatcher
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update

class GhostHandAccessibilityService : AccessibilityService() {
    internal val windowEvents = MutableStateFlow(0L)
    internal val tools by lazy { AndroidToolsDispatcher(this) }
    internal val overlay by lazy { TaskMarqueeOverlay(this) }

    override fun onServiceConnected() {
        super.onServiceConnected()
        ghostHand.accessibility.value = this
        KeepAliveForegroundService.start(this)
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        if (event != null && event.packageName?.toString() != packageName) {
            windowEvents.update { it + 1 }
        }
    }

    override fun onInterrupt() {
        tools.inspector.clear()
    }

    override fun onUnbind(intent: Intent?): Boolean {
        disconnect()
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        disconnect()
        super.onDestroy()
    }

    private fun disconnect() {
        if (ghostHand.accessibility.value === this) ghostHand.accessibility.value = null
        tools.inspector.clear()
        overlay.finishCapture()
        overlay.remove()
        if (!KeepAliveForegroundService.accessibilityEnabled(this)) {
            stopService(Intent(this, KeepAliveForegroundService::class.java))
        }
    }
}
