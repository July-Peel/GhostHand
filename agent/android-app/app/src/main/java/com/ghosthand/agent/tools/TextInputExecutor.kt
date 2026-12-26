package com.ghosthand.agent.tools

import android.content.Context
import android.os.Build
import android.os.Bundle
import android.view.accessibility.AccessibilityNodeInfo
import com.ghosthand.agent.ghostHand
import com.ghosthand.agent.ipc.*
import com.topjohnwu.superuser.Shell
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.*

@Suppress("DEPRECATION")
internal class TextInputExecutor(
    private val context: Context,
    private val inspector: UiInspector,
    private val clipboard: ClipboardTool,
) {
    suspend fun input(args: JsonObject, expectedWindow: String): JsonObject {
        inspector.requireWindow(expectedWindow)
        val id = args.number("element_id")
        val text = args.string("text")
        val clear = args.boolean("clear_first")
        val submit = args.boolean("submit")
        val mode = args.string("mode")

        // Root 最优先：点击聚焦 + 全选清除 + ASCII 直输或剪贴板粘贴 + 回车提交，无需无障碍权限。
        if (AndroidOpsHandlers.rootAvailable()) {
            val target = if (id > 0) inspector.cachedElement(id, expectedWindow) else null
            val rootResult = runCatching {
                inputViaRoot(target, text, clear, submit, mode)
            }.getOrNull()
            if (rootResult != null) return rootResult
        }

        // 无 Root 或 Root 执行失败时回退无障碍服务。
        if (context.ghostHand.accessibility.value == null) {
            throw ToolError("E_HELPER_UNAVAILABLE")
        }
        val own = id <= 0
        val node = if (own) inspector.focusedInput() else inspector.node(id, expectedWindow)
        if (node == null) throw ToolError("当前没有可编辑的输入框")
        try {
            if (!node.isEditable || !node.isEnabled) throw ToolError("当前控件不可编辑")
            if (!node.isFocused) {
                val focused = node.performAction(AccessibilityNodeInfo.ACTION_FOCUS) ||
                    node.performAction(AccessibilityNodeInfo.ACTION_CLICK)
                if (!focused) throw ToolError("无法聚焦输入框")
                delay(65)
            }
            if (!node.refresh()) throw ToolError("E_UI_INSPECT_AGAIN")
            inspector.requireWindow(expectedWindow)
            // Preserve the rest of the field and the current selection on incremental input.
            val old = node.text?.toString().orEmpty().takeUnless { node.isShowingHintText }.orEmpty()
            val first = node.textSelectionStart.takeIf { it in 0..old.length } ?: old.length
            val last = node.textSelectionEnd.takeIf { it in 0..old.length } ?: first
            val updated = if (clear) text else old.replaceRange(minOf(first, last), maxOf(first, last), text)
            val canSetText = !node.isPassword || clear || old.isEmpty()
            if (mode == "paste" || !canSetText || !setText(node, updated)) {
                if (mode == "type" || node.isPassword) throw ToolError("E_CAP_UNSUPPORTED")
                if (clear && old.isNotEmpty() &&
                    !node.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, Bundle().apply {
                        putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, 0)
                        putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, old.length)
                    }) && !setText(node, "")) {
                    throw ToolError("输入框不支持清空")
                }
                clipboard.set(text)
                if (!node.performAction(AccessibilityNodeInfo.ACTION_PASTE)) throw ToolError("输入框不支持设置文本或粘贴")
            }
            val entered = submit && Build.VERSION.SDK_INT >= 30 && node.performAction(
                AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.id,
            )
            return buildJsonObject {
                put("status", "ok")
                put("submitted", entered)
                if (submit && !entered) put("needs_enter", true)
            }
        } finally {
            if (own) node.recycle()
        }
    }

    private suspend fun inputViaRoot(
        target: UiInspector.CachedElement?,
        text: String,
        clear: Boolean,
        submit: Boolean,
        mode: String,
    ): JsonObject? {
        if (target != null) {
            val cx = target.bounds.centerX()
            val cy = target.bounds.centerY()
            val tapped = withContext(Dispatchers.IO) {
                Shell.cmd("input tap $cx $cy").exec().isSuccess
            }
            if (!tapped) return null
            delay(80)
        }
        if (clear) {
            withContext(Dispatchers.IO) {
                // Android 12+ 支持 `input keycombination`（Ctrl+A + DEL）；旧版退化到移到行尾并退格。
                val combo = Shell.cmd("input keycombination 113 29 && input keyevent 67").exec()
                if (!combo.isSuccess) {
                    Shell.cmd("input keyevent 123 && input keyevent 67 67 67 67 67 67 67 67 67 67 67 67").exec()
                }
            }
        }
        if (text.isNotEmpty()) {
            val canDirectType = mode != "paste" && text.all {
                it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it in "._:@/-+ "
            }
            if (canDirectType) {
                val escaped = text.replace(" ", "%s")
                val typed = withContext(Dispatchers.IO) {
                    Shell.cmd("input text '$escaped'").exec().isSuccess
                }
                if (!typed) return null
            } else {
                if (mode == "type") return null
                // ClipboardManager.setPrimaryClip 必须在主线程调用，再经 Root 注入 KEYCODE_PASTE(279)。
                clipboard.set(text)
                delay(40)
                val pasted = withContext(Dispatchers.IO) {
                    Shell.cmd("input keyevent 279").exec().isSuccess
                }
                if (!pasted) return null
            }
        }
        val submitted = if (submit) {
            withContext(Dispatchers.IO) {
                Shell.cmd("input keyevent 66").exec().isSuccess
            }
        } else {
            false
        }
        return buildJsonObject {
            put("status", "ok")
            put("submitted", submitted)
            if (submit && !submitted) put("needs_enter", true)
        }
    }

    private fun setText(node: AccessibilityNodeInfo, text: String): Boolean =
        node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text)
        })
}
