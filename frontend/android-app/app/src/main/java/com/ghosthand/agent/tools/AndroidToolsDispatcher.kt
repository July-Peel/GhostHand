package com.ghosthand.agent.tools

import android.app.KeyguardManager
import android.os.PowerManager
import com.ghosthand.agent.ipc.*
import com.ghosthand.agent.service.GhostHandAccessibilityService
import kotlinx.serialization.json.*

internal class AndroidToolsDispatcher(private val service: GhostHandAccessibilityService) {
    val inspector = UiInspector(service)
    private val gesture = GestureExecutor(service, inspector)
    private val clipboard = ClipboardTool(service)
    private val textInput = TextInputExecutor(inspector, clipboard)
    private val waiter = UiWaiter(inspector, service.windowEvents)
    private val launcher = AppLauncher(service)

    private fun ensureUnlocked() {
        if (!requireNotNull(service.getSystemService(PowerManager::class.java)).isInteractive ||
            requireNotNull(service.getSystemService(KeyguardManager::class.java)).isKeyguardLocked) {
            throw ToolError("E_DESKTOP_LOCKED")
        }
    }

    suspend fun execute(call: JsonObject): JsonObject {
        ensureUnlocked()
        val args = call.obj("arguments")
        val window = call.string("window_id")
        return when (call.string("tool_name")) {
            "ui.inspect" -> inspector.inspect(args)
            "device.get_status" -> inspector.inspect(args, retain = false, count = 1)
            "ui.click" -> gesture.click(args, window, call.boolean("approved"))
            "ui.input_text" -> textInput.input(args, window)
            "ui.scroll_swipe" -> gesture.scroll(args, window)
            "ui.press_key" -> gesture.press(args)
            "ui.wait_for" -> waiter.waitFor(args, ::ensureUnlocked)
            "app.launch" -> launcher.launch(args)
            "clipboard.manage" -> clipboard.manage(args)
            else -> throw ToolError("E_CAP_UNSUPPORTED")
        }
    }
}
