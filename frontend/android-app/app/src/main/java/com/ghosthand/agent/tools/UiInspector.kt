package com.ghosthand.agent.tools

import android.graphics.Rect
import android.util.DisplayMetrics
import android.view.WindowManager
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import com.ghosthand.agent.ipc.*
import com.ghosthand.agent.service.GhostHandAccessibilityService
import java.util.ArrayDeque
import kotlinx.serialization.json.*

@Suppress("DEPRECATION")
internal class UiInspector(private val service: GhostHandAccessibilityService) {
    private data class Cached(val node: AccessibilityNodeInfo, val bounds: Rect, val name: String, val label: String)
    private data class Entry(
        val node: AccessibilityNodeInfo,
        val bounds: Rect,
        val role: String,
        val spoken: String,
        val click: Boolean,
        val parentClick: Entry?,
        val labels: LinkedHashSet<String> = linkedSetOf(),
    ) {
        fun label(): String = (spoken.ifBlank { labels.joinToString(" ") }).take(64)
    }

    private val cache = mutableMapOf<Int, Cached>()
    private var window = ""
    private var nextId = 1000

    fun clear() {
        cache.values.forEach { it.node.recycle() }
        cache.clear()
        window = ""
    }

    fun screen(): Rect {
        val windowManager = requireNotNull(service.getSystemService(WindowManager::class.java))
        val metrics = DisplayMetrics()
        windowManager.defaultDisplay.getRealMetrics(metrics)
        return Rect(0, 0, metrics.widthPixels, metrics.heightPixels)
    }

    private fun windowId(id: Int) = (id.toLong() + 1).toString()

    private fun activeRoot(): AccessibilityNodeInfo? = service.rootInActiveWindow

    private fun findRoot(requested: String): AccessibilityNodeInfo? {
        val windows = service.windows
        try {
            if (requested.isNotEmpty()) {
                return windows.firstOrNull {
                    windowId(it.id) == requested && it.type != AccessibilityWindowInfo.TYPE_ACCESSIBILITY_OVERLAY
                }?.root
            }
            val active = activeRoot()
            if (active != null && active.packageName?.toString() != service.packageName &&
                windows.none { it.id == active.windowId && it.type == AccessibilityWindowInfo.TYPE_ACCESSIBILITY_OVERLAY }) {
                return active
            }
            active?.recycle()
            val apps = windows.filter { it.type == AccessibilityWindowInfo.TYPE_APPLICATION }
                .sortedByDescending { (if (it.isActive) 2 else 0) + (if (it.isFocused) 1 else 0) }
            for (candidate in apps) {
                val root = candidate.root ?: continue
                if (root.packageName?.toString() != service.packageName) return root
                root.recycle()
            }
            return null
        } finally {
            windows.forEach { it.recycle() }
        }
    }

    fun requireWindow(expected: String) {
        if (expected.isBlank()) return
        val root = findRoot("") ?: throw ToolError("E_UI_INSPECT_AGAIN")
        try {
            if (windowId(root.windowId) != expected) throw ToolError("E_UI_INSPECT_AGAIN")
        } finally {
            root.recycle()
        }
    }

    fun node(id: Int, expected: String): AccessibilityNodeInfo {
        val entry = cache[id] ?: throw ToolError("E_UI_INSPECT_AGAIN")
        if (expected.isNotBlank() && expected != window) throw ToolError("E_UI_INSPECT_AGAIN")
        requireWindow(window)
        val node = entry.node
        val now = Rect()
        if (!node.refresh() || !node.isVisibleToUser || !node.isEnabled) throw ToolError("E_UI_INSPECT_AGAIN")
        node.getBoundsInScreen(now)
        if (!now.intersect(screen()) || now != entry.bounds || spoken(node) != entry.name) {
            throw ToolError("E_UI_INSPECT_AGAIN")
        }
        return node
    }

    fun targetedLabel(args: JsonObject): String {
        val id = args.number("element_id")
        if (id > 0) return cache[id]?.label.orEmpty()
        val x = args.number("x", -1)
        val y = args.number("y", -1)
        val frame = try { inspect(JsonObject(emptyMap()), retain = false) } catch (_: ToolError) { return "" }
        val targets = frame.array("elements").map { it.jsonObject }.filter { element ->
            val bounds = element.array("bounds").map { it.jsonPrimitive.int }
            element.boolean("clickable") && x in bounds[0] until bounds[0] + bounds[2] &&
                y in bounds[1] until bounds[1] + bounds[3]
        }
        return targets.minByOrNull {
            val bounds = it.array("bounds").map { value -> value.jsonPrimitive.int }
            bounds[2] * bounds[3]
        }?.string("name").orEmpty()
    }

    fun focusedInput(): AccessibilityNodeInfo? {
        val root = findRoot("") ?: return null
        return try { root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) } finally { root.recycle() }
    }

    fun inspect(args: JsonObject, retain: Boolean = true, count: Int = 90): JsonObject {
        val root = findRoot(args.string("window_id")) ?: throw ToolError("E_UI_INSPECT_AGAIN")
        val screen = screen()
        val activeWindow = windowId(root.windowId)
        val app = root.packageName?.toString().orEmpty()
        val windowBounds = Rect().also(root::getBoundsInScreen)
        if (!windowBounds.intersect(screen)) windowBounds.set(screen)
        val label = runCatching {
            val info = service.packageManager.getApplicationInfo(app, 0)
            service.packageManager.getApplicationLabel(info).toString()
        }.getOrDefault(app)
        val title = root.window?.let { window ->
            try { window.title?.toString().orEmpty() } finally { window.recycle() }
        }.orEmpty().ifBlank { label }
        if (retain) {
            clear()
            window = activeWindow
        }
        val filter = args.string("filter_text")
        val interactiveOnly = args.boolean("interactive_only")
        val depthLimit = args.number("max_depth", 8).coerceIn(1, 12)
        val visitLimit = if (filter.isBlank()) 800 else 2000
        data class Pending(val node: AccessibilityNodeInfo, val depth: Int, val parentClick: Entry?)
        val queue = ArrayDeque<Pending>()
        val entries = mutableListOf<Entry>()
        queue.add(Pending(root, 0, null))
        try {
            while (queue.isNotEmpty() && entries.size < visitLimit) {
                val (node, depth, parentClick) = queue.removeFirst()
                val bounds = Rect().also(node::getBoundsInScreen)
                val visible = node.isVisibleToUser && bounds.intersect(screen)
                val entry = Entry(node, bounds, role(node), spoken(node), visible && node.isClickable, parentClick)
                entries.add(entry)
                val ancestor = if (entry.click) entry else parentClick
                if (visible && !node.isPassword && !entry.click && !entry.spoken.isBlank() && !node.isEditable) {
                    parentClick?.labels?.add(entry.spoken.take(64))
                }
                if (depth < depthLimit && !node.isPassword) {
                    val children = node.childCount.coerceAtMost(visitLimit - entries.size - queue.size)
                    repeat(children.coerceAtLeast(0)) { index ->
                        node.getChild(index)?.let { queue.add(Pending(it, depth + 1, ancestor)) }
                    }
                }
            }
            val elements = buildJsonArray {
                var added = 0
                for (entry in entries) {
                    val node = entry.node
                    if (!node.isVisibleToUser || entry.bounds.isEmpty ||
                        !Rect.intersects(entry.bounds, screen)) continue
                    val name = entry.label()
                    val actionable = node.isClickable || node.isLongClickable || node.isEditable || node.isScrollable
                    if (interactiveOnly && !actionable) continue
                    if (!actionable && (name.isBlank() || entry.parentClick != null && entry.parentClick.labels.contains(entry.spoken))) continue
                    val value = if (node.isEditable && !node.isPassword) node.text?.toString().orEmpty().take(512) else ""
                    val resource = node.viewIdResourceName.orEmpty().take(256)
                    if (filter.isNotBlank() && listOf(name, value, resource).none { it.contains(filter, ignoreCase = true) }) continue
                    if (nextId == Int.MAX_VALUE) nextId = 1000
                    val id = if (retain) ++nextId else 0
                    if (retain) cache[id] = Cached(AccessibilityNodeInfo.obtain(node), entry.bounds, entry.spoken, name)
                    add(buildJsonObject {
                        if (retain) put("id", id)
                        put("role", entry.role)
                        put("name", name)
                        put("value", value)
                        put("bounds", entry.bounds.asBounds())
                        put("automation_id", resource)
                        put("focused", node.isFocused)
                        put("clickable", node.isClickable)
                        put("scrollable", node.isScrollable)
                        put("enabled", node.isEnabled)
                        if (node.isPassword) put("password", true)
                    })
                    if (++added >= count) break
                }
            }
            return buildJsonObject {
                put("window_id", activeWindow)
                put("active_app", app)
                put("active_app_label", label)
                put("window_title", title.take(120))
                put("screen_size", numbers(screen.width(), screen.height()))
                put("screen_origin", numbers(0, 0))
                put("window_bounds", windowBounds.asBounds())
                put("elements", elements)
            }
        } finally {
            entries.forEach { it.node.recycle() }
            queue.forEach { it.node.recycle() }
        }
    }

    private fun spoken(node: AccessibilityNodeInfo): String {
        if (node.isPassword) return "密码"
        return node.contentDescription?.toString()?.takeIf { it.isNotBlank() }
            ?: node.text?.toString()?.takeIf { it.isNotBlank() }
            ?: node.hintText?.toString().orEmpty()
    }

    private fun role(node: AccessibilityNodeInfo): String = when {
        node.isEditable -> "edit"
        else -> when (node.className?.toString()?.substringAfterLast('.')) {
            "EditText", "AutoCompleteTextView" -> "edit"
            "Button", "ImageButton" -> "button"
            "CheckBox", "CheckedTextView" -> "checkbox"
            "RadioButton" -> "radio"
            "Switch", "ToggleButton" -> "switch"
            "TextView" -> "text"
            "ImageView" -> "image"
            "RecyclerView", "ListView", "GridView", "ScrollView", "HorizontalScrollView" -> "list"
            "WebView" -> "webview"
            "TabWidget" -> "tab"
            "SeekBar" -> "slider"
            else -> if (node.isClickable) "button" else "group"
        }
    }

    private fun Rect.asBounds() = numbers(left, top, width(), height())
}
