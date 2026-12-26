package com.ghosthand.agent.tools

import android.content.Context
import android.graphics.Rect
import android.util.DisplayMetrics
import android.util.Xml
import android.view.WindowManager
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import com.ghosthand.agent.ghostHand
import com.ghosthand.agent.ipc.*
import com.ghosthand.agent.service.GhostHandAccessibilityService
import com.topjohnwu.superuser.Shell
import java.io.StringReader
import java.util.ArrayDeque
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.*
import org.xmlpull.v1.XmlPullParser

@Suppress("DEPRECATION")
internal class UiInspector(private val context: Context) {
    internal data class CachedElement(
        val node: AccessibilityNodeInfo?,
        val bounds: Rect,
        val name: String,
        val label: String,
        val editable: Boolean,
        val password: Boolean,
    )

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

    private data class RootNode(
        val bounds: Rect,
        val pkg: String,
        val className: String,
        val resourceId: String,
        val text: String,
        val contentDesc: String,
        val clickable: Boolean,
        val longClickable: Boolean,
        val scrollable: Boolean,
        val enabled: Boolean,
        val focused: Boolean,
        val checkable: Boolean,
        val checked: Boolean,
        val selected: Boolean,
        val password: Boolean,
        val editable: Boolean,
        val role: String,
        val spoken: String,
        val parentClick: RootNode?,
        val labels: LinkedHashSet<String> = linkedSetOf(),
    ) {
        fun label(): String = (spoken.ifBlank { labels.joinToString(" ") }).take(64)
    }

    private val cache = mutableMapOf<Int, CachedElement>()
    private val rootWindowPackages = mutableMapOf<String, String>()
    private var window = ""
    private var nextId = 1000

    private fun accessibility(): GhostHandAccessibilityService? = context.ghostHand.accessibility.value

    fun clear() {
        cache.values.forEach { it.node?.recycle() }
        cache.clear()
        window = ""
    }

    fun screen(): Rect {
        val windowManager = requireNotNull(context.getSystemService(WindowManager::class.java))
        val metrics = DisplayMetrics()
        windowManager.defaultDisplay.getRealMetrics(metrics)
        return Rect(0, 0, metrics.widthPixels, metrics.heightPixels)
    }

    private fun windowId(id: Int) = (id.toLong() + 1).toString()

    // 协议校验要求 window_id 长度 <= 24，使用 10 字符短哈希标识并保留包名映射。
    private fun rootWindowId(pkg: String): String {
        val id = "r_%08x".format(pkg.hashCode())
        rootWindowPackages[id] = pkg
        return id
    }

    private fun activeRoot(service: GhostHandAccessibilityService): AccessibilityNodeInfo? =
        service.rootInActiveWindow

    private fun findRoot(service: GhostHandAccessibilityService, requested: String): AccessibilityNodeInfo? {
        val windows = service.windows
        try {
            if (requested.isNotEmpty()) {
                return windows.firstOrNull {
                    windowId(it.id) == requested && it.type != AccessibilityWindowInfo.TYPE_ACCESSIBILITY_OVERLAY
                }?.root
            }
            val active = activeRoot(service)
            if (active != null && active.packageName?.toString() != context.packageName &&
                windows.none { it.id == active.windowId && it.type == AccessibilityWindowInfo.TYPE_ACCESSIBILITY_OVERLAY }) {
                return active
            }
            active?.recycle()
            val apps = windows.filter { it.type == AccessibilityWindowInfo.TYPE_APPLICATION }
                .sortedByDescending { (if (it.isActive) 2 else 0) + (if (it.isFocused) 1 else 0) }
            for (candidate in apps) {
                val root = candidate.root ?: continue
                if (root.packageName?.toString() != context.packageName) return root
                root.recycle()
            }
            return null
        } finally {
            windows.forEach { it.recycle() }
        }
    }

    suspend fun requireWindow(expected: String) {
        if (expected.isBlank()) return
        if (expected.startsWith("r_")) {
            if (AndroidOpsHandlers.rootAvailable()) {
                val expectedPkg = rootWindowPackages[expected].orEmpty()
                if (expectedPkg.isNotEmpty()) {
                    val currentPkg = withContext(Dispatchers.IO) { queryFocusedPackageViaRoot() }
                    if (currentPkg.isNotEmpty() && currentPkg != expectedPkg) {
                        throw ToolError("E_UI_INSPECT_AGAIN")
                    }
                }
                return
            }
        }
        val service = accessibility() ?: return
        val root = findRoot(service, "") ?: throw ToolError("E_UI_INSPECT_AGAIN")
        try {
            if (windowId(root.windowId) != expected) throw ToolError("E_UI_INSPECT_AGAIN")
        } finally {
            root.recycle()
        }
    }

    suspend fun cachedElement(id: Int, expected: String): CachedElement {
        val entry = cache[id] ?: throw ToolError("E_UI_INSPECT_AGAIN")
        if (expected.isNotBlank() && expected != window) throw ToolError("E_UI_INSPECT_AGAIN")
        requireWindow(window)
        val node = entry.node
        if (node != null) {
            val now = Rect()
            if (!node.refresh() || !node.isVisibleToUser || !node.isEnabled) throw ToolError("E_UI_INSPECT_AGAIN")
            node.getBoundsInScreen(now)
            if (!now.intersect(screen()) || now != entry.bounds || spoken(node) != entry.name) {
                throw ToolError("E_UI_INSPECT_AGAIN")
            }
        } else {
            val boundsCopy = Rect(entry.bounds)
            if (boundsCopy.isEmpty || !boundsCopy.intersect(screen())) {
                throw ToolError("E_UI_INSPECT_AGAIN")
            }
        }
        return entry
    }

    suspend fun node(id: Int, expected: String): AccessibilityNodeInfo? =
        cachedElement(id, expected).node

    suspend fun targetedLabel(args: JsonObject): String {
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
        val service = accessibility() ?: return null
        val root = findRoot(service, "") ?: return null
        return try { root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) } finally { root.recycle() }
    }

    /** 优先通过 Root `uiautomator dump` 采集界面树；无 Root 或动态页面 idle 超时时立即回退无障碍服务。 */
    suspend fun inspect(args: JsonObject, retain: Boolean = true, count: Int = 120): JsonObject {
        if (AndroidOpsHandlers.rootAvailable()) {
            val rootResult = runCatching { inspectViaRoot(args, retain, count) }.getOrNull()
            if (rootResult != null) return rootResult
        }
        val service = accessibility() ?: throw ToolError(
            if (AndroidOpsHandlers.rootAvailable()) "E_UI_INSPECT_AGAIN" else "E_HELPER_UNAVAILABLE",
        )
        return inspectViaAccessibility(service, args, retain, count)
    }

    private suspend fun inspectViaRoot(args: JsonObject, retain: Boolean, count: Int): JsonObject? {
        val (xml, focusedPkg) = withContext(Dispatchers.IO) {
            val tmpPath = "/data/local/tmp/gh_ui_${android.os.Process.myPid()}_${System.nanoTime()}.xml"
            val res = Shell.cmd(
                "(command -v timeout >/dev/null 2>&1 && timeout 4s uiautomator dump '$tmpPath' || uiautomator dump '$tmpPath') >/dev/null 2>&1 && cat '$tmpPath'; rm -f '$tmpPath'",
            ).exec()
            val rawXml = res.out.joinToString("\n").trim()
            val pkg = queryFocusedPackageViaRoot()
            rawXml to pkg
        }
        if (xml.isEmpty() || !xml.contains("<node")) return null

        val screen = screen()
        val filter = args.string("filter_text")
        val interactiveOnly = args.boolean("interactive_only")
        // Android 布局容器嵌套较深，未显式传 max_depth 时默认遍历到 24 层，避免裁掉深层按钮和文本。
        val depthLimit = args.number("max_depth", 24).coerceIn(1, 32)
        val visitLimit = if (filter.isBlank()) 1200 else 2500

        val parsedNodes = parseUiAutomatorXml(xml, screen, depthLimit, visitLimit)
        if (parsedNodes.isEmpty()) return null

        // 优先过滤出非本应用、非 systemui 的前台应用包名。
        val app = focusedPkg.takeIf { it.isNotBlank() && it != context.packageName }
            ?: parsedNodes.firstOrNull {
                it.pkg.isNotBlank() && it.pkg != context.packageName && it.pkg != "com.android.systemui"
            }?.pkg
            ?: parsedNodes.firstOrNull { it.pkg.isNotBlank() && it.pkg != context.packageName }?.pkg
            ?: parsedNodes.first().pkg
        val activeWindow = rootWindowId(app)
        val label = runCatching {
            val info = context.packageManager.getApplicationInfo(app, 0)
            context.packageManager.getApplicationLabel(info).toString()
        }.getOrDefault(app)

        if (retain) {
            clear()
            window = activeWindow
        }

        val elements = buildJsonArray {
            var added = 0
            for (node in parsedNodes) {
                if (node.pkg == context.packageName && app != context.packageName) continue
                if (node.bounds.isEmpty || !Rect.intersects(node.bounds, screen)) continue
                val name = node.label()
                val actionable = node.clickable || node.longClickable || node.editable || node.scrollable
                if (interactiveOnly && !actionable) continue
                if (!actionable && (name.isBlank() || (node.parentClick != null && node.parentClick.labels.contains(node.spoken)))) continue
                val value = if (node.editable && !node.password) node.text.take(512) else ""
                val resource = node.resourceId.take(256)
                if (filter.isNotBlank() && listOf(name, node.text, node.contentDesc, value, resource).none { it.contains(filter, ignoreCase = true) }) continue
                if (nextId == Int.MAX_VALUE) nextId = 1000
                val id = if (retain) ++nextId else 0
                if (retain) {
                    cache[id] = CachedElement(
                        node = null,
                        bounds = Rect(node.bounds),
                        name = node.spoken,
                        label = name,
                        editable = node.editable,
                        password = node.password,
                    )
                }
                add(buildJsonObject {
                    if (retain) put("id", id)
                    put("role", node.role)
                    put("name", name)
                    put("value", value)
                    put("bounds", node.bounds.asBounds())
                    put("automation_id", resource)
                    put("focused", node.focused)
                    put("clickable", node.clickable)
                    put("scrollable", node.scrollable)
                    put("enabled", node.enabled)
                    if (!node.password && node.text.isNotBlank()) put("text", node.text.take(256))
                    if (!node.password && node.contentDesc.isNotBlank()) put("content_desc", node.contentDesc.take(256))
                    val shortClass = node.className.substringAfterLast('.')
                    if (shortClass.isNotBlank()) put("class", shortClass.take(64))
                    if (node.longClickable) put("long_clickable", true)
                    if (node.checkable) {
                        put("checkable", true)
                        put("checked", node.checked)
                    }
                    if (node.selected) put("selected", true)
                    if (node.password) put("password", true)
                })
                if (++added >= count) break
            }
        }
        return buildJsonObject {
            put("window_id", activeWindow)
            put("active_app", app)
            put("active_app_label", label)
            put("window_title", label.take(120))
            put("screen_size", numbers(screen.width(), screen.height()))
            put("screen_origin", numbers(0, 0))
            put("window_bounds", screen.asBounds())
            put("elements", elements)
        }
    }

    private fun parseUiAutomatorXml(
        xml: String,
        screen: Rect,
        depthLimit: Int,
        visitLimit: Int,
    ): List<RootNode> {
        val result = mutableListOf<RootNode>()
        val parentClickStack = mutableListOf<RootNode?>()
        val parser = Xml.newPullParser()
        parser.setFeature(XmlPullParser.FEATURE_PROCESS_NAMESPACES, false)
        parser.setInput(StringReader(xml))
        var nodeDepth = -1
        var event = parser.eventType
        while (event != XmlPullParser.END_DOCUMENT && result.size < visitLimit) {
            when (event) {
                XmlPullParser.START_TAG -> {
                    if (parser.name == "node") {
                        nodeDepth++
                        val parentClick = parentClickStack.lastOrNull()
                        val bounds = parseBounds(parser.getAttributeValue(null, "bounds").orEmpty())
                        val clipped = Rect(bounds)
                        val visible = !bounds.isEmpty && clipped.intersect(screen)
                        val pkg = parser.getAttributeValue(null, "package").orEmpty()
                        val className = parser.getAttributeValue(null, "class").orEmpty()
                        val resourceId = parser.getAttributeValue(null, "resource-id").orEmpty()
                        val text = parser.getAttributeValue(null, "text").orEmpty()
                        val contentDesc = parser.getAttributeValue(null, "content-desc").orEmpty()
                        val clickable = parser.getAttributeValue(null, "clickable") == "true"
                        val longClickable = parser.getAttributeValue(null, "long-clickable") == "true"
                        val scrollable = parser.getAttributeValue(null, "scrollable") == "true"
                        val enabled = parser.getAttributeValue(null, "enabled") != "false"
                        val focused = parser.getAttributeValue(null, "focused") == "true"
                        val checkable = parser.getAttributeValue(null, "checkable") == "true"
                        val checked = parser.getAttributeValue(null, "checked") == "true"
                        val selected = parser.getAttributeValue(null, "selected") == "true"
                        val password = parser.getAttributeValue(null, "password") == "true"
                        val shortClass = className.substringAfterLast('.')
                        val editable = shortClass == "EditText" || shortClass == "AutoCompleteTextView"
                        val spoken = when {
                            password -> "密码"
                            contentDesc.isNotBlank() -> contentDesc
                            else -> text
                        }
                        val role = roleForClass(className, editable, clickable)
                        val node = RootNode(
                            bounds = if (visible) clipped else bounds,
                            pkg = pkg,
                            className = className,
                            resourceId = resourceId,
                            text = text,
                            contentDesc = contentDesc,
                            clickable = clickable,
                            longClickable = longClickable,
                            scrollable = scrollable,
                            enabled = enabled,
                            focused = focused,
                            checkable = checkable,
                            checked = checked,
                            selected = selected,
                            password = password,
                            editable = editable,
                            role = role,
                            spoken = spoken,
                            parentClick = parentClick,
                        )
                        if (nodeDepth <= depthLimit) {
                            result.add(node)
                            if (visible && !password && !clickable && spoken.isNotBlank() && !editable) {
                                parentClick?.labels?.add(spoken.take(64))
                            }
                        }
                        parentClickStack.add(if (visible && clickable) node else parentClick)
                    }
                }
                XmlPullParser.END_TAG -> {
                    if (parser.name == "node") {
                        nodeDepth = (nodeDepth - 1).coerceAtLeast(-1)
                        if (parentClickStack.isNotEmpty()) parentClickStack.removeAt(parentClickStack.lastIndex)
                    }
                }
            }
            event = parser.next()
        }
        return result
    }

    private fun parseBounds(raw: String): Rect {
        val m = boundsRegex.matchEntire(raw.trim()) ?: return Rect()
        val l = m.groupValues[1].toIntOrNull() ?: return Rect()
        val t = m.groupValues[2].toIntOrNull() ?: return Rect()
        val r = m.groupValues[3].toIntOrNull() ?: return Rect()
        val b = m.groupValues[4].toIntOrNull() ?: return Rect()
        return if (r > l && b > t) Rect(l, t, r, b) else Rect()
    }

    private fun queryFocusedPackageViaRoot(): String {
        val res = Shell.cmd(
            "dumpsys activity activities 2>/dev/null | grep -E 'topResumedActivity|mResumedActivity|ResumedActivity' | head -n 4; " +
                "dumpsys window 2>/dev/null | grep -E 'mCurrentFocus|mFocusedApp' | head -n 4",
        ).exec()
        val text = res.out.joinToString("\n")
        val match = focusPackageRegex.find(text)
        return match?.groupValues?.getOrNull(1).orEmpty()
    }

    private fun inspectViaAccessibility(
        service: GhostHandAccessibilityService,
        args: JsonObject,
        retain: Boolean,
        count: Int,
    ): JsonObject {
        val root = findRoot(service, args.string("window_id")) ?: throw ToolError("E_UI_INSPECT_AGAIN")
        val screen = screen()
        val activeWindow = windowId(root.windowId)
        val app = root.packageName?.toString().orEmpty()
        val windowBounds = Rect().also(root::getBoundsInScreen)
        if (!windowBounds.intersect(screen)) windowBounds.set(screen)
        val label = runCatching {
            val info = context.packageManager.getApplicationInfo(app, 0)
            context.packageManager.getApplicationLabel(info).toString()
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
        val depthLimit = args.number("max_depth", 24).coerceIn(1, 32)
        val visitLimit = if (filter.isBlank()) 1200 else 2500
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
                    val rawText = if (!node.isPassword) node.text?.toString().orEmpty() else ""
                    val rawDesc = if (!node.isPassword) node.contentDescription?.toString().orEmpty() else ""
                    val value = if (node.isEditable && !node.isPassword) rawText.take(512) else ""
                    val resource = node.viewIdResourceName.orEmpty().take(256)
                    if (filter.isNotBlank() && listOf(name, rawText, rawDesc, value, resource).none { it.contains(filter, ignoreCase = true) }) continue
                    if (nextId == Int.MAX_VALUE) nextId = 1000
                    val id = if (retain) ++nextId else 0
                    if (retain) {
                        cache[id] = CachedElement(
                            node = AccessibilityNodeInfo.obtain(node),
                            bounds = entry.bounds,
                            name = entry.spoken,
                            label = name,
                            editable = node.isEditable,
                            password = node.isPassword,
                        )
                    }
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
                        if (rawText.isNotBlank()) put("text", rawText.take(256))
                        if (rawDesc.isNotBlank()) put("content_desc", rawDesc.take(256))
                        val shortClass = node.className?.toString()?.substringAfterLast('.').orEmpty()
                        if (shortClass.isNotBlank()) put("class", shortClass.take(64))
                        if (node.isLongClickable) put("long_clickable", true)
                        if (node.isCheckable) {
                            put("checkable", true)
                            put("checked", node.isChecked)
                        }
                        if (node.isSelected) put("selected", true)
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

    private fun role(node: AccessibilityNodeInfo): String =
        roleForClass(node.className?.toString().orEmpty(), node.isEditable, node.isClickable)

    private fun roleForClass(className: String, editable: Boolean, clickable: Boolean): String = when {
        editable -> "edit"
        else -> when (className.substringAfterLast('.')) {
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
            else -> if (clickable) "button" else "group"
        }
    }

    private fun Rect.asBounds() = numbers(left, top, width(), height())

    private companion object {
        val boundsRegex = Regex("\\[(-?\\d+),(-?\\d+)\\]\\[(-?\\d+),(-?\\d+)\\]")
        val focusPackageRegex = Regex("([A-Za-z][A-Za-z0-9_]*(?:\\.[A-Za-z][A-Za-z0-9_]*)+)/")
    }
}
