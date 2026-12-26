package com.ghosthand.agent.tools

import android.os.Build
import android.os.Bundle
import android.view.accessibility.AccessibilityNodeInfo
import com.ghosthand.agent.ipc.*
import kotlinx.coroutines.delay
import kotlinx.serialization.json.*

@Suppress("DEPRECATION")
internal class TextInputExecutor(private val inspector: UiInspector, private val clipboard: ClipboardTool) {
    suspend fun input(args: JsonObject, expectedWindow: String): JsonObject {
        inspector.requireWindow(expectedWindow)
        val id = args.number("element_id")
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
            val text = args.string("text")
            val clear = args.boolean("clear_first")
            // Preserve the rest of the field and the current selection on incremental input.
            val old = node.text?.toString().orEmpty().takeUnless { node.isShowingHintText }.orEmpty()
            val first = node.textSelectionStart.takeIf { it in 0..old.length } ?: old.length
            val last = node.textSelectionEnd.takeIf { it in 0..old.length } ?: first
            val updated = if (clear) text else old.replaceRange(minOf(first, last), maxOf(first, last), text)
            val canSetText = !node.isPassword || clear || old.isEmpty()
            val mode = args.string("mode")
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
            val submit = args.boolean("submit")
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

    private fun setText(node: AccessibilityNodeInfo, text: String): Boolean =
        node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text)
        })
}
