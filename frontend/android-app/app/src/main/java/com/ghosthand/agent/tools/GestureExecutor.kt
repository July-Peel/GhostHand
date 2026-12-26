package com.ghosthand.agent.tools

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Context
import android.graphics.Path
import android.graphics.Point
import android.graphics.Rect
import android.view.accessibility.AccessibilityNodeInfo
import com.ghosthand.agent.ghostHand
import com.ghosthand.agent.ipc.*
import com.ghosthand.agent.service.GhostHandAccessibilityService
import com.topjohnwu.superuser.Shell
import kotlin.coroutines.resume
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.*

internal class GestureExecutor(
    private val context: Context,
    private val inspector: UiInspector,
) {
    private fun accessibility(): GhostHandAccessibilityService? = context.ghostHand.accessibility.value

    suspend fun click(args: JsonObject, expectedWindow: String, approved: Boolean): JsonObject {
        if (args.boolean("hover_only") || args.array("modifiers").isNotEmpty() || args.string("button") == "middle") {
            throw ToolError("E_CAP_UNSUPPORTED")
        }
        inspector.requireWindow(expectedWindow)
        val screen = inspector.screen()
        val longPress = args.string("button") == "right"
        val twice = args.boolean("double")
        val id = args.number("element_id")
        val target = if (id > 0) inspector.cachedElement(id, expectedWindow) else null
        if (!approved && confirmLabel.matches(inspector.targetedLabel(args).trim())) {
            throw ToolError("E_CONFIRM_REQUIRED")
        }
        val point = if (target != null) {
            val bounds = Rect(target.bounds)
            if (!bounds.intersect(screen)) throw ToolError("E_UI_INSPECT_AGAIN")
            Point(bounds.centerX(), bounds.centerY())
        } else {
            Point(args.number("x", -1), args.number("y", -1))
        }
        checkPoint(point, screen)

        // Root 最优先：直接通过 `input tap` / `input swipe` 注入触摸事件，无需无障碍权限。
        if (AndroidOpsHandlers.rootAvailable()) {
            val rootOk = withContext(Dispatchers.IO) {
                val cmd = when {
                    longPress -> "input swipe ${point.x} ${point.y} ${point.x} ${point.y} 550"
                    twice -> "input tap ${point.x} ${point.y} && sleep 0.08 && input tap ${point.x} ${point.y}"
                    else -> "input tap ${point.x} ${point.y}"
                }
                Shell.cmd(cmd).exec().isSuccess
            }
            if (rootOk) return ok()
        }

        // 无 Root 或 Root 执行失败时回退无障碍服务。
        val service = accessibility() ?: throw ToolError("E_HELPER_UNAVAILABLE")
        val node = target?.node
        if (node != null && !twice) {
            val action = if (longPress) AccessibilityNodeInfo.ACTION_LONG_CLICK else AccessibilityNodeInfo.ACTION_CLICK
            if (node.performAction(action)) return ok()
        }
        val path = Path().apply { moveTo(point.x.toFloat(), point.y.toFloat()) }
        val builder = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0, if (longPress) 550 else 60))
        if (twice && !longPress) builder.addStroke(GestureDescription.StrokeDescription(path, 140, 60))
        dispatch(service, builder.build())
        return ok()
    }

    suspend fun scroll(args: JsonObject, expectedWindow: String): JsonObject {
        inspector.requireWindow(expectedWindow)
        val screen = inspector.screen()
        val from = args.array("from_xy")
        val to = args.array("to_xy")
        val start: Point
        val end: Point
        if (from.size == 2 && to.size == 2) {
            start = Point(from[0].jsonPrimitive.int, from[1].jsonPrimitive.int)
            end = Point(to[0].jsonPrimitive.int, to[1].jsonPrimitive.int)
        } else {
            val direction = args.string("direction", "down")
            val horizontal = direction == "left" || direction == "right"
            val axis = if (horizontal) screen.width() else screen.height()
            val distance = args.number("distance", (axis * 0.45f).toInt()).coerceIn(1, (axis * 0.76f).toInt())
            val x = safe(args.number("x", screen.centerX()), screen.width())
            val y = safe(args.number("y", screen.centerY()), screen.height())
            val sign = if (direction == "down" || direction == "right") -1 else 1
            if (horizontal) {
                start = Point(safe(x - sign * distance / 2, screen.width()), y)
                end = Point(safe(start.x + sign * distance, screen.width()), y)
            } else {
                start = Point(x, safe(y - sign * distance / 2, screen.height()))
                end = Point(x, safe(start.y + sign * distance, screen.height()))
            }
        }
        checkPoint(start, screen)
        checkPoint(end, screen)

        // Root 最优先：直接通过 `input swipe` 注入滑动手势。
        if (AndroidOpsHandlers.rootAvailable()) {
            val rootOk = withContext(Dispatchers.IO) {
                Shell.cmd("input swipe ${start.x} ${start.y} ${end.x} ${end.y} 300").exec().isSuccess
            }
            if (rootOk) return ok()
        }

        // 无 Root 或 Root 执行失败时回退无障碍手势。
        val service = accessibility() ?: throw ToolError("E_HELPER_UNAVAILABLE")
        val path = Path().apply {
            moveTo(start.x.toFloat(), start.y.toFloat())
            lineTo(end.x.toFloat(), end.y.toFloat())
        }
        dispatch(
            service,
            GestureDescription.Builder()
                .addStroke(GestureDescription.StrokeDescription(path, 0, 300))
                .build(),
        )
        return ok()
    }

    suspend fun press(args: JsonObject): JsonObject {
        val key = args.array("keys").singleOrNull()?.jsonPrimitive?.content?.lowercase()
            ?: throw ToolError("E_CAP_UNSUPPORTED")
        val repeatCount = args.number("repeat", 1).coerceIn(1, 50)

        // Root 最优先：通过 `input keyevent` / `cmd statusbar` 注入系统按键。
        if (AndroidOpsHandlers.rootAvailable()) {
            val rootCmd = rootCommandForKey(key)
            if (rootCmd != null) {
                val rootOk = withContext(Dispatchers.IO) {
                    for (i in 0 until repeatCount) {
                        if (!Shell.cmd(rootCmd).exec().isSuccess) {
                            return@withContext false
                        }
                    }
                    true
                }
                if (rootOk) return ok()
            }
        }

        // 无 Root 或 Root 失败时回退无障碍全局动作。
        val service = accessibility() ?: throw ToolError("E_HELPER_UNAVAILABLE")
        val action = when (key) {
            "back", "escape" -> AccessibilityService.GLOBAL_ACTION_BACK
            "home" -> AccessibilityService.GLOBAL_ACTION_HOME
            "recents", "appswitch" -> AccessibilityService.GLOBAL_ACTION_RECENTS
            "notifications" -> AccessibilityService.GLOBAL_ACTION_NOTIFICATIONS
            "quicksettings" -> AccessibilityService.GLOBAL_ACTION_QUICK_SETTINGS
            else -> throw ToolError("E_CAP_UNSUPPORTED")
        }
        repeat(repeatCount) {
            if (!service.performGlobalAction(action)) throw ToolError("系统未执行该按键")
        }
        return ok()
    }

    private fun rootCommandForKey(key: String): String? = when (key) {
        "back", "escape" -> "input keyevent 4"
        "home" -> "input keyevent 3"
        "recents", "appswitch" -> "input keyevent 187"
        "notifications" -> "cmd statusbar expand-notifications"
        "quicksettings" -> "cmd statusbar expand-settings"
        "enter", "return" -> "input keyevent 66"
        "backspace", "delete" -> "input keyevent 67"
        "tab" -> "input keyevent 61"
        "space" -> "input keyevent 62"
        "up" -> "input keyevent 19"
        "down" -> "input keyevent 20"
        "left" -> "input keyevent 21"
        "right" -> "input keyevent 22"
        "volume_up", "volumeup" -> "input keyevent 24"
        "volume_down", "volumedown" -> "input keyevent 25"
        "mute" -> "input keyevent 164"
        "menu" -> "input keyevent 82"
        "power" -> "input keyevent 26"
        "search" -> "input keyevent 84"
        "paste" -> "input keyevent 279"
        "copy" -> "input keyevent 278"
        "cut" -> "input keyevent 277"
        else -> null
    }

    private fun safe(value: Int, extent: Int): Int {
        val margin = (extent * 0.1f).toInt()
        return value.coerceIn(margin, (extent - 1 - margin).coerceAtLeast(margin))
    }

    private fun checkPoint(point: Point, screen: Rect) {
        if (!screen.contains(point.x, point.y)) throw ToolError("坐标超出 Android 屏幕")
    }

    private suspend fun dispatch(service: GhostHandAccessibilityService, gesture: GestureDescription) {
        val completed = suspendCancellableCoroutine { continuation ->
            val callback = object : AccessibilityService.GestureResultCallback() {
                override fun onCompleted(gestureDescription: GestureDescription?) {
                    if (continuation.isActive) continuation.resume(true)
                }

                override fun onCancelled(gestureDescription: GestureDescription?) {
                    if (continuation.isActive) continuation.resume(false)
                }
            }
            if (!service.dispatchGesture(gesture, callback, null) && continuation.isActive) continuation.resume(false)
        }
        if (!completed) throw ToolError("手势被系统取消")
    }

    private val confirmLabel = Regex(
        "^(发送(?:消息|短信)?|发布(?:帖子|文章|动态)?|确认(?:发送|发布|付款|支付|转账|卸载)|立即(?:支付|付款)|支付|付款|转账|卸载|send(?: message)?|publish|post|(?:confirm )?(?:pay|transfer|uninstall))$",
        RegexOption.IGNORE_CASE,
    )

    private fun ok() = buildJsonObject { put("status", "ok") }
}
