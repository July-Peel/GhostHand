package com.ghosthand.agent.service

import android.accessibilityservice.AccessibilityService
import android.content.Intent
import android.view.accessibility.AccessibilityEvent
import com.ghosthand.agent.ghostHand
import kotlinx.coroutines.flow.update

class GhostHandAccessibilityService : AccessibilityService() {
    override fun onServiceConnected() {
        super.onServiceConnected()
        ghostHand.accessibility.value = this
        KeepAliveForegroundService.start(this)
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        if (event != null && event.packageName?.toString() != packageName) {
            ghostHand.windowEvents.update { it + 1 }
        }
    }

    override fun onInterrupt() {
        // 工具实例由 HelperSession 持有，无障碍中断不影响 Root 路径执行。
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
    }
}
