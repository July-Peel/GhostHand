package com.ghosthand.agent.tools

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.graphics.Path
import android.graphics.Point
import android.graphics.Rect
import android.view.accessibility.AccessibilityNodeInfo
import com.ghosthand.agent.ipc.*
import com.ghosthand.agent.service.GhostHandAccessibilityService
import kotlin.coroutines.resume
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.serialization.json.*

internal class GestureExecutor(
    private val service: GhostHandAccessibilityService,
    private val inspector: UiInspector,
) {
    suspend fun click(args: JsonObject, expectedWindow: String, approved: Boolean): JsonObject {
        if (args.boolean("hover_only") || args.array("modifiers").isNotEmpty() || args.string("button") == "middle") {
            throw ToolError("E_CAP_UNSUPPORTED")
        }
        inspector.requireWindow(expectedWindow)
        val screen = inspector.screen()
        val longPress = args.string("button") == "right"
        val twice = args.boolean("double")
        val id = args.number("element_id")
        val target = if (id > 0) inspector.node(id, expectedWindow) else null
        if (!approved && confirmLabel.matches(inspector.targetedLabel(args).trim())) {
            throw ToolError("E_CONFIRM_REQUIRED")
        }
        val point = if (target != null) {
            val node = target
            val action = if (longPress) AccessibilityNodeInfo.ACTION_LONG_CLICK else AccessibilityNodeInfo.ACTION_CLICK
            if (!twice && node.performAction(action)) return ok()
            val bounds = Rect().also(node::getBoundsInScreen)
            if (!bounds.intersect(screen)) throw ToolError("E_UI_INSPECT_AGAIN")
            Point(bounds.centerX(), bounds.centerY())
        } else {
            Point(args.number("x", -1), args.number("y", -1))
        }
        checkPoint(point, screen)
        val path = Path().apply { moveTo(point.x.toFloat(), point.y.toFloat()) }
        val builder = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0, if (longPress) 550 else 60))
        if (twice && !longPress) builder.addStroke(GestureDescription.StrokeDescription(path, 140, 60))
        dispatch(builder.build())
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
        val path = Path().apply {
            moveTo(start.x.toFloat(), start.y.toFloat())
            lineTo(end.x.toFloat(), end.y.toFloat())
        }
        dispatch(GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0, 300))
            .build())
        return ok()
    }

    fun press(args: JsonObject): JsonObject {
        val key = args.array("keys").singleOrNull()?.jsonPrimitive?.content?.lowercase()
            ?: throw ToolError("E_CAP_UNSUPPORTED")
        val action = when (key) {
            "back", "escape" -> AccessibilityService.GLOBAL_ACTION_BACK
            "home" -> AccessibilityService.GLOBAL_ACTION_HOME
            "recents", "appswitch" -> AccessibilityService.GLOBAL_ACTION_RECENTS
            "notifications" -> AccessibilityService.GLOBAL_ACTION_NOTIFICATIONS
            "quicksettings" -> AccessibilityService.GLOBAL_ACTION_QUICK_SETTINGS
            else -> throw ToolError("E_CAP_UNSUPPORTED")
        }
        repeat(args.number("repeat", 1).coerceIn(1, 50)) {
            if (!service.performGlobalAction(action)) throw ToolError("系统未执行该按键")
        }
        return ok()
    }

    private fun safe(value: Int, extent: Int): Int {
        val margin = (extent * 0.1f).toInt()
        return value.coerceIn(margin, (extent - 1 - margin).coerceAtLeast(margin))
    }

    private fun checkPoint(point: Point, screen: Rect) {
        if (!screen.contains(point.x, point.y)) throw ToolError("坐标超出 Android 屏幕")
    }

    private suspend fun dispatch(gesture: GestureDescription) {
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
