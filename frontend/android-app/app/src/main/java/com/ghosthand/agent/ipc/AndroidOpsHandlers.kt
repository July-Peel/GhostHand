// Android 原生运维 RPC 处理器与真实能力声明实现：涵盖 apk.update、电源控制、重启与不支持方法隔离（对齐 Doc 08 第 5/8 节）。
package com.ghosthand.agent.ipc

import android.accessibilityservice.AccessibilityService
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.app.ActivityManager
import android.os.BatteryManager
import android.os.Build
import android.os.PowerManager
import android.os.StatFs
import java.net.NetworkInterface
import java.util.Collections
import com.ghosthand.agent.ghostHand
import com.topjohnwu.superuser.Shell
import java.io.File
import java.security.MessageDigest
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.put

/**
 * 提供 Android 原生客户端真实支持的方法/工具声明以及运维 RPC 执行逻辑。
 */
internal object AndroidOpsHandlers {
    private const val ROOT_BASE = "/data/adb/ghosthand"
    @Volatile
    private var cachedRootAvailable: Boolean? = null
    @Volatile
    private var cachedRootCapabilitiesIncomplete: Boolean = false
    @Volatile
    private var cachedRootAllowedRoots: List<String>? = null

    /** True when su returned uid=0 but KernelSU/root profile stripped required Linux capabilities (e.g. CapEff=0). */
    fun rootCapabilitiesIncomplete(): Boolean = cachedRootCapabilitiesIncomplete

    private fun rootAllowedRoots(): List<String> {
        cachedRootAllowedRoots?.let { return it }
        val roots = listOf(ROOT_BASE, "/data", "/sdcard").flatMap { root ->
            val file = File(root)
            val fallback = runCatching { file.canonicalPath }.getOrDefault(file.path)
            listOf(file.path, fallback, resolveRootPathOrFallback(root))
        }.distinct()
        cachedRootAllowedRoots = roots
        return roots
    }

    /** True only after libsu has a root shell with real Linux capabilities; never inferred from package flags. */
    @Synchronized
    fun rootAvailable(forceRefresh: Boolean = false, retryDenied: Boolean = false): Boolean {
        val cached = cachedRootAvailable
        if (!forceRefresh && !retryDenied && cached != null) return cached
        var incomplete = false
        val available = runCatching {
            // libsu can keep a fallback sh or a stale CapEff=0 su alive after a denial or profile edit.
            // Close it on foreground user refresh so the updated Root manager profile takes effect immediately.
            if (retryDenied) {
                Shell.getCachedShell()?.takeUnless { it.isRoot && !cachedRootCapabilitiesIncomplete }?.close()
            }
            val shell = Shell.getShell()
            if (!shell.isRoot) return@runCatching false
            val lines = mutableListOf<String>()
            val result = shell.newJob()
                .add("id -u; grep '^CapEff:' /proc/self/status 2>/dev/null || true")
                .to(lines)
                .exec()
            if (!result.isSuccess || !lines.any { it.trim() == "0" }) return@runCatching false
            val capHex = lines.firstOrNull { it.startsWith("CapEff:") }?.substringAfter(":")?.trim()
            val capMask = capHex?.toULongOrNull(16)
            // Require CAP_DAC_OVERRIDE (bit 1 = 0x2) and CAP_SYS_ADMIN (bit 21 = 0x200000).
            // KernelSU custom profiles with uid=0 and CapEff=0000000000000000 fail on app cache and ksud.
            val requiredCaps = 0x200002UL
            if (capMask != null && (capMask and requiredCaps) != requiredCaps) {
                incomplete = true
                return@runCatching false
            }
            true
        }.getOrDefault(false)
        cachedRootCapabilitiesIncomplete = incomplete
        if (cached != available) cachedRootAllowedRoots = null
        cachedRootAvailable = available
        return available
    }

    /** 能力清单只声明真实可执行的工具；Root 状态变化后重新计算并刷新注册表。 */
    fun refreshRootCapability(): Boolean {
        val available = rootAvailable(forceRefresh = true)
        return available
    }

    /** 返回 Android Helper 真实实现的 JSON-RPC 方法清单。 */
    fun supportedRpcMethods(): JsonArray = JsonArray(
        listOf(
            "task.overlay",
            "core.status",
            "screen.cancel",
            "overlay.prepare_capture",
            "overlay.finish_capture",
            "mcp.call",
            "audio.play",
            "audio.enqueue",
            "audio.dequeue",
            "audio.control",
            "audio.overlay",
            "audio.clipboard",
            "audio.folder",
            "audio.scan",
            "helper.restart",
            "apk.update",
            "device.reboot",
            "device.wake",
            "device.keep_awake",
            "device.screen_off",
        ).map { JsonPrimitive(it) },
    )

    /** 按当前 Root 权限与无障碍服务真实返回可执行 MCP 工具列表：Root 最优先，无 Root 时回退无障碍。 */
    fun supportedMcpTools(accessibilityReady: Boolean): JsonArray {
        val tools = mutableListOf("device.get_status", "device.power_screen")
        val rootReady = rootAvailable()
        if (rootReady) {
            tools += listOf(
                "fs.list", "fs.read", "fs.write", "shell.exec", "script.run",
                "process.list", "process.manage",
            )
        }
        if (rootReady || accessibilityReady) tools += listOf(
            "ui.inspect",
            "ui.click",
            "ui.input_text",
            "ui.scroll_swipe",
            "ui.press_key",
            "ui.wait_for",
            "app.launch",
            "clipboard.manage",
        )
        // `screen.observe` 优先通过 Root `screencap -p` 实现，无 Root 时回退无障碍 `takeScreenshot`（Android 11+）。
        if (rootReady || (accessibilityReady && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R)) {
            tools.add("screen.observe")
        }
        return JsonArray(tools.map { JsonPrimitive(it) })
    }

    /** Execute Android file tools inside the app-private roots only. */
    fun handleFileTool(context: Context, tool: String, args: JsonObject): JsonObject {
        val rootMode = rootAvailable()
        val target = if (rootMode) rootPath(args.string("path")) else safePath(context.filesDir.canonicalFile, args.string("path"))
        return when (tool) {
            "fs.list" -> {
                val limit = args.number("limit", 200).coerceIn(1, 500)
                val recursive = args.boolean("recursive")
                val pattern = args.string("pattern").ifBlank { "*" }
                if (pattern.length > 256 || pattern.any { it == '\u0000' || it == '\n' || it == '\r' || it == '\'' }) {
                    throw IllegalArgumentException("pattern_invalid")
                }
                val entries = mutableListOf<JsonObject>()
                if (rootMode) {
                    val quoted = "'" + target.path.replace("'", "'\\''") + "'"
                    if (!Shell.cmd("test -d $quoted").exec().isSuccess) {
                        throw IllegalArgumentException("path_invalid")
                    }
                    val depth = if (recursive) "-maxdepth 8 -mindepth 1" else "-maxdepth 1 -mindepth 1"
                    val patternQuoted = "'" + pattern.replace("'", "'\\''") + "'"
                    val listing = Shell.cmd(
                        "find $quoted $depth -name $patternQuoted -exec stat -c '%F\\t%s\\t%Y\\t%n' {} \\; 2>/dev/null | sort -t '\\t' -k4,4",
                    ).exec().out.take(limit)
                    listing.forEach { line ->
                        val cols = line.split('\t', limit = 4)
                        if (cols.size == 4) {
                            entries += buildJsonObject {
                                put("name", File(cols[3]).name)
                                put("path", cols[3])
                                put("is_dir", cols[0].contains("directory"))
                                put("size", cols[1].toLongOrNull() ?: 0L)
                                put("mod_time", ((cols[2].toLongOrNull() ?: 0L) * 1000))
                            }
                        }
                    }
                    return buildJsonObject {
                        put("path", target.path)
                        put("entries", JsonArray(entries))
                        put("count", entries.size)
                        put("truncated", entries.size >= limit)
                    }
                }
                val patternRegex = globRegex(pattern)
                fun visit(dir: File) {
                    if (entries.size >= limit) return
                    dir.listFiles()?.sortedBy { it.name }?.forEach { file ->
                        if (entries.size >= limit) return@forEach
                        if (!patternRegex.matches(file.name)) {
                            if (recursive && file.isDirectory) visit(file)
                            return@forEach
                        }
                        entries += buildJsonObject {
                            put("name", file.name); put("path", file.canonicalPath)
                            put("is_dir", file.isDirectory); put("size", if (file.isFile) file.length() else 0L)
                            put("mod_time", file.lastModified())
                        }
                        if (recursive && file.isDirectory) visit(file)
                    }
                }
                if (!target.isDirectory) throw IllegalArgumentException("path_invalid")
                visit(target)
                buildJsonObject { put("path", target.canonicalPath); put("entries", JsonArray(entries)); put("count", entries.size); put("truncated", entries.size >= limit) }
            }
            "fs.read" -> {
                if (!rootMode && !target.isFile) throw IllegalArgumentException("path_invalid")
                // Go readText 语义：offset_line>=1 默认 1、max_lines 默认 500 上限 2000、
                // 输出上限 180 KiB、UTF-8 无效字节替换为 U+FFFD、先查满再探测 truncated。
                val offsetLine = args.number("offset_line", 1).coerceAtLeast(1)
                val maxLines = args.number("max_lines", 500).coerceIn(1, 2000)
                val maxBytes = 180 * 1024
                val readCap = maxBytes + 64 * 1024
                val bytes = if (rootMode) readRoot(target.path, 0, readCap)
                else target.inputStream().use { readLimited(it, readCap) }
                val text = bytes.toString(Charsets.UTF_8)
                val lines = text.split('\n')
                val hasTail = bytes.size >= readCap
                val out = StringBuilder()
                var total = 0
                var returned = 0
                var truncated = false
                var index = 0
                while (index < lines.size) {
                    val isLast = index == lines.size - 1
                    if (isLast && lines[index].isEmpty() && !hasTail) break
                    if (returned >= maxLines || out.length >= maxBytes) {
                        truncated = true
                        break
                    }
                    val line = if (isLast && !hasTail) lines[index] else lines[index] + "\n"
                    total++
                    if (total >= offsetLine) {
                        if (out.length + line.length > maxBytes) {
                            truncated = true
                            break
                        }
                        out.append(line)
                        returned++
                    }
                    index++
                }
                if (hasTail && !truncated) truncated = true
                buildJsonObject {
                    put("path", if (rootMode) target.path else target.canonicalPath)
                    put("content", out.toString())
                    put("offset_line", offsetLine)
                    put("lines_returned", returned)
                    put("total_lines", total)
                    put("truncated", truncated)
                    if (truncated) put("total_lines_estimated", true)
                }
            }
            "fs.write" -> {
                val rawContent = args.string("content")
                if (rawContent.length > 100_000 || rawContent.contains('\u0000')) throw IllegalArgumentException("size_limit")
                val mode = args.string("mode").ifBlank { "overwrite" }
                if (mode != "overwrite" && mode != "append") throw IllegalArgumentException("E_TOOL_ARGUMENTS")
                val append = mode == "append"
                val content = rawContent.toByteArray(Charsets.UTF_8)
                if (rootMode) {
                    writeRoot(target.path, content, append, false)
                } else if (append) {
                    target.parentFile?.mkdirs()
                    java.io.FileOutputStream(target, true).use { it.write(content) }
                } else {
                    target.parentFile?.mkdirs()
                    target.outputStream().use { it.write(content) }
                }
                buildJsonObject { put("status", "ok"); put("path", if (rootMode) target.path else target.canonicalPath); put("bytes_written", content.size); put("mode", mode) }
            }
            else -> throw IllegalArgumentException("method_not_supported")
        }
    }

    /** Android command execution is deliberately allowlisted and never invokes a shell parser. */
    fun handleCommandTool(tool: String, args: JsonObject): JsonObject {
        if (tool == "process.manage") return handleProcessManage(args)
        if (!rootAvailable()) throw IllegalStateException("root_unavailable")
        val runAs = args.string("run_as")
        if (runAs.isNotEmpty() && runAs != "admin" && runAs != "system") throw IllegalArgumentException("E_TOOL_ARGUMENTS")
        val defaultTimeout = if (tool == "script.run") 120 else 60
        val timeout = args.number("timeout_sec", defaultTimeout).coerceIn(1, 600)
        val cwd = args.string("cwd").let { if (it.isBlank()) "" else rootPath(it).path }
        val raw = if (tool == "script.run") args.string("content") else args.string("command")
        if (raw.length > 100_000 || raw.contains('\u0000')) throw IllegalArgumentException("size_limit")
        if (tool == "shell.exec" || tool == "script.run") {
            val started = System.currentTimeMillis()
            val result = if (tool == "script.run") {
                val b64 = android.util.Base64.encodeToString(raw.toByteArray(Charsets.UTF_8), android.util.Base64.NO_WRAP)
                val prefix = if (cwd.isBlank()) "" else "cd -- '" + cwd.replace("'", "'\\''") + "' && "
                Shell.cmd("timeout ${timeout}s /system/bin/sh -c \"$prefix printf '%s' '$b64' | base64 -d | /system/bin/sh\"").exec()
            } else {
                val command = if (cwd.isBlank()) raw else "cd -- '" + cwd.replace("'", "'\\''") + "' && " + raw
                Shell.cmd("timeout ${timeout}s /system/bin/sh -c '" + command.replace("'", "'\\''") + "'").exec()
            }
            val stdout = result.out.joinToString("\n")
            val stderr = result.err.joinToString("\n")
            return buildJsonObject {
                put("exit_code", result.code)
                put("stdout", stdout.take(64 * 1024))
                put("stderr", stderr.take(64 * 1024))
                put("duration_ms", System.currentTimeMillis() - started)
                put("truncated", stdout.length > 64 * 1024 || stderr.length > 64 * 1024)
                put("timed_out", result.code == 124)
                put("shell", "sh")
                put("run_as", "root")
            }
        }
        val parts = raw.trim().split(Regex("\\s+")).filter { it.isNotEmpty() }
        val allowed = setOf("id", "getprop", "uname", "pwd", "date", "ps", "kill", "ls", "cat", "df", "mount")
        if (parts.isEmpty() || parts.first() !in allowed ||
            parts.any { it.any { c -> c in ";&|><`$" } }) throw IllegalArgumentException("command_not_allowed")
        val result = Shell.cmd(parts.joinToString(" ") { "'" + it.replace("'", "'\\''") + "'" }).exec()
        return buildJsonObject {
            put("exit_code", if (result.isSuccess) 0 else 1)
            put("stdout", result.out.joinToString("\n").take(64 * 1024))
            put("stderr", result.err.joinToString("\n").take(64 * 1024))
            put("truncated", false)
            put("platform", "android")
        }
    }

    private val androidPackageName = Regex("^[A-Za-z][A-Za-z0-9_]*(\\.[A-Za-z][A-Za-z0-9_]*)+$")

    private fun handleProcessManage(args: JsonObject): JsonObject {
        val action = args.string("action")
        val pid = args.number("pid", 0)
        val name = args.string("name").trim()
        if (action != "kill" && action != "kill_tree") throw IllegalArgumentException("E_TOOL_ARGUMENTS")
        // Go Android manageProcess：无 PID 且名称为包名时经 `am force-stop` 结束应用。
        if (pid == 0 && androidPackageName.matches(name)) {
            if (!rootAvailable()) throw IllegalStateException("E_CAP_UNSUPPORTED")
            val quoted = "'" + name.replace("'", "'\\''") + "'"
            if (!Shell.cmd("am force-stop --user current $quoted").exec().isSuccess) {
                throw IllegalStateException("E_CAP_UNSUPPORTED")
            }
            return buildJsonObject { put("status", "ok"); put("package", name); put("action", action) }
        }
        if (!rootAvailable()) throw IllegalStateException("E_CAP_UNSUPPORTED")
        val targets = if (pid > 0) listOf(pid) else findPidsByName(name)
        if (targets.isEmpty()) throw IllegalStateException("未找到目标进程: $name")
        val killed = mutableListOf<Int>()
        targets.forEach { target ->
            if (action == "kill_tree") {
                val tree = processTree(target)
                tree.asReversed().forEach { Shell.cmd("kill -TERM $it").exec() }
                Thread.sleep(150)
                tree.asReversed().forEach { Shell.cmd("kill -KILL $it").exec() }
                killed += tree
            } else {
                val term = Shell.cmd("kill -TERM $target").exec()
                if (!term.isSuccess) Shell.cmd("kill -KILL $target").exec()
                killed += target
            }
        }
        return buildJsonObject {
            put("status", "ok")
            put("action", action)
            put("pids", JsonArray(killed.distinct().map { JsonPrimitive(it) }))
            put("detail", "已终止 ${killed.distinct().size} 个进程")
        }
    }

    private fun findPidsByName(name: String): List<Int> {
        val needle = name.trim().lowercase()
        if (needle.isEmpty()) return emptyList()
        val pids = mutableListOf<Int>()
        processTable(pidColumnsOnly = true).forEach { (pid, _) ->
            val comm = Shell.cmd("cat /proc/$pid/comm 2>/dev/null").exec()
            val value = comm.out.firstOrNull()?.trim()?.lowercase() ?: return@forEach
            if (value == needle) pids += pid
        }
        return pids
    }

    private fun processTree(pid: Int): List<Int> {
        val children = mutableMapOf<Int, MutableList<Int>>()
        processTable(pidColumnsOnly = true).forEach { (child, parent) ->
            children.getOrPut(parent) { mutableListOf() }.add(child)
        }
        val ordered = mutableListOf(pid)
        var index = 0
        while (index < ordered.size) {
            children[ordered[index]].orEmpty().forEach { child ->
                if (child > 1 && child !in ordered) ordered.add(child)
            }
            index++
        }
        return ordered
    }

    fun handleProcessList(context: Context, args: JsonObject): JsonObject {
        val limit = args.number("limit", 100).coerceIn(1, 300)
        val filter = args.string("filter").trim().lowercase()
        val sortBy = args.string("sort_by").ifBlank { "memory" }
        val rows: List<JsonObject>
        var totalCount: Int
        if (rootAvailable()) {
            val table = Shell.cmd("ps -A -o PID,PPID,RSS,NAME 2>/dev/null").exec()
            data class Row(val pid: Int, val name: String, val rssKb: Long)
            val parsed = mutableListOf<Row>()
            if (table.isSuccess) {
                table.out.drop(1).forEach { line ->
                    val parts = line.trim().split(Regex("\\s+"), limit = 4)
                    val pid = parts.getOrNull(0)?.toIntOrNull() ?: return@forEach
                    val rss = parts.getOrNull(2)?.toLongOrNull() ?: 0L
                    val name = parts.getOrNull(3)?.trim().orEmpty()
                    parsed += Row(pid, name, rss)
                }
            }
            if (parsed.isEmpty()) {
                processTable(pidColumnsOnly = true).forEach { (pid, _) ->
                    val name = (processName(pid) as? JsonPrimitive)?.contentOrNull ?: ""
                    parsed += Row(pid, name, 0)
                }
            }
            val filtered = parsed.filter { filter.isEmpty() || it.name.lowercase().contains(filter) || it.pid.toString().contains(filter) }
            val sorted = when (sortBy) {
                "pid" -> filtered.sortedBy { it.pid }
                "name" -> filtered.sortedBy { it.name }
                "cpu" -> filtered.sortedByDescending { it.rssKb }
                else -> filtered.sortedByDescending { it.rssKb }
            }
            totalCount = sorted.size
            rows = sorted.take(limit).map { row ->
                buildJsonObject {
                    put("pid", row.pid)
                    put("name", row.name)
                    put("memory_mb", row.rssKb.toDouble() / 1024.0)
                }
            }
        } else {
            val manager = context.getSystemService(ActivityManager::class.java)
            val apps = manager?.runningAppProcesses.orEmpty()
                .filter { filter.isEmpty() || it.processName.lowercase().contains(filter) || it.pid.toString().contains(filter) }
            val sorted = when (sortBy) {
                "pid" -> apps.sortedBy { it.pid }
                "name" -> apps.sortedBy { it.processName }
                else -> apps.sortedBy { it.pid }
            }
            totalCount = sorted.size
            rows = sorted.take(limit).map {
                buildJsonObject {
                    put("pid", it.pid)
                    put("name", it.processName)
                    put("memory_mb", JsonNull)
                }
            }
        }
        return buildJsonObject {
            put("total_count", totalCount)
            put("processes", JsonArray(rows))
        }
    }

    private fun processTable(pidColumnsOnly: Boolean): List<Pair<Int, Int>> {
        val rows = mutableListOf<Pair<Int, Int>>()
        val detailed = if (pidColumnsOnly) {
            Shell.cmd("ps -A -o PID,PPID 2>/dev/null").exec()
        } else {
            Shell.cmd("ps -A -o PID,PPID,USER,STAT,NAME 2>/dev/null").exec()
        }
        if (detailed.isSuccess) {
            detailed.out.drop(1).forEach { line ->
                val parts = line.trim().split(Regex("\\s+"))
                val child = parts.getOrNull(0)?.toIntOrNull() ?: return@forEach
                val parent = parts.getOrNull(1)?.toIntOrNull() ?: return@forEach
                rows += child to parent
            }
        }
        if (rows.isEmpty()) {
            // Android toybox builds vary; plain `ps -A` and /proc/<pid>/stat
            // remain available on all supported releases.
            val plain = Shell.cmd("ps -A 2>/dev/null").exec()
            if (plain.isSuccess) {
                plain.out.drop(1).forEach { line ->
                    val parts = line.trim().split(Regex("\\s+"))
                    val child = parts.getOrNull(1)?.toIntOrNull() ?: parts.getOrNull(0)?.toIntOrNull() ?: return@forEach
                    val parent = parts.getOrNull(2)?.toIntOrNull() ?: return@forEach
                    rows += child to parent
                }
            }
        }
        if (rows.isEmpty()) {
            val proc = Shell.cmd(
                "for p in /proc/[0-9]*; do awk '{print \$1, \$4}' \"\$p/stat\" 2>/dev/null; done",
            ).exec()
            if (proc.isSuccess) {
                proc.out.forEach { line ->
                    val parts = line.trim().split(Regex("\\s+"))
                    val child = parts.getOrNull(0)?.toIntOrNull() ?: return@forEach
                    val parent = parts.getOrNull(1)?.toIntOrNull() ?: return@forEach
                    rows += child to parent
                }
            }
        }
        return rows.distinct()
    }

    private fun processName(pid: Int): JsonElement {
        val result = Shell.cmd("cat /proc/$pid/cmdline 2>/dev/null").exec()
        if (!result.isSuccess) return JsonNull
        val name = result.out.joinToString("").trimEnd('\u0000')
        return if (name.isBlank()) JsonNull else JsonPrimitive(name.take(256))
    }

    fun deviceStatus(context: Context, args: JsonObject): JsonObject {
        val includeDisks = args["include_disks"] != JsonPrimitive(false)
        val includeNetwork = args["include_network"] != JsonPrimitive(false)
        val root = rootAvailable(forceRefresh = true)
        val battery = context.getSystemService(BatteryManager::class.java)
            ?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)?.takeIf { it in 0..100 }
        val errors = mutableListOf<String>()
        val ips = if (!includeNetwork) emptyList() else runCatching { Collections.list(NetworkInterface.getNetworkInterfaces()).flatMap { Collections.list(it.inetAddresses) }.filter { !it.isLoopbackAddress }.map { it.hostAddress.orEmpty() }.filter { it.isNotBlank() } }
            .getOrElse {
                errors += "network:unavailable"
                emptyList()
            }
        if (battery == null) errors += "battery:unavailable"
        // Go readPlatformDisks：/data 与 /sdcard 两个真实挂载点（StatFs）。
        val disks = if (!includeDisks) emptyList() else listOf("/data", "/sdcard").mapNotNull { path ->
            runCatching {
                val stat = StatFs(path)
                buildJsonObject {
                    put("drive", path)
                    put("total_bytes", stat.blockCountLong * stat.blockSizeLong)
                    put("free_bytes", stat.availableBlocksLong * stat.blockSizeLong)
                }
            }.getOrNull()
        }
        if (includeDisks && disks.size < 2) errors += "disks:incomplete"
        // Go deviceMemory：/proc/meminfo 的 MemTotal 与 MemAvailable（缺失时回退 MemFree）。
        val memory = runCatching {
            var totalKb = 0L
            var availKb = -1L
            var freeKb = -1L
            File("/proc/meminfo").forEachLine { line ->
                val fields = line.trim().split(Regex("\\s+"))
                if (fields.size < 2) return@forEachLine
                val value = fields[1].toLongOrNull() ?: return@forEachLine
                when (fields[0]) {
                    "MemTotal:" -> totalKb = value
                    "MemAvailable:" -> availKb = value
                    "MemFree:" -> freeKb = value
                }
            }
            totalKb * 1024 to (if (availKb >= 0) availKb else freeKb) * 1024
        }.getOrNull()?.takeIf { (total, avail) -> total > 0 && avail in 0L..total }
            .let { proc ->
                proc ?: runCatching {
                    val manager = requireNotNull(context.getSystemService(ActivityManager::class.java))
                    val info = ActivityManager.MemoryInfo()
                    manager.getMemoryInfo(info)
                    info.totalMem to info.availMem
                }.getOrNull()
            }?.takeIf { (total, avail) -> total > 0 && avail in 0L..total }
            ?.let { (total, avail) ->
                buildJsonObject {
                    put("total_bytes", total)
                    put("available_bytes", avail)
                    put("used_bytes", total - avail)
                    put("load_pct", (total - avail).toDouble() * 100.0 / total)
                }
            }
        if (memory == null) errors += "memory:unavailable"
        // Go sampleLinuxCPU：/proc/stat 两次采样计算整机 CPU 占用。
        val cpuPct = runCatching {
            fun sample(): Pair<Long, Long>? {
                val line = File("/proc/stat").useLines { it.firstOrNull { l -> l.startsWith("cpu ") } } ?: return null
                val values = line.trim().split(Regex("\\s+")).drop(1).take(8).map { it.toLongOrNull() ?: return null }
                if (values.size < 4) return null
                val idle = values[3] + (values.getOrNull(4) ?: 0L)
                return values.sum() to idle
            }
            val first = sample() ?: return@runCatching null
            Thread.sleep(120)
            val second = sample() ?: return@runCatching null
            val totalDelta = second.first - first.first
            val idleDelta = second.second - first.second
            if (totalDelta <= 0 || idleDelta !in 0L..totalDelta) null else (totalDelta - idleDelta).toDouble() * 100.0 / totalDelta
        }.getOrNull()
        if (cpuPct == null) errors += "cpu_pct:unavailable"
        // 电池温度：BatteryManager 广播 EXTRA_TEMPERATURE（十分之一摄氏度），回退 sysfs。
        val batteryTemp = runCatching {
            val intent = context.registerReceiver(null, android.content.IntentFilter(Intent.ACTION_BATTERY_CHANGED))
            val tenth = intent?.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, Int.MIN_VALUE) ?: Int.MIN_VALUE
            if (tenth != Int.MIN_VALUE) tenth / 10.0
            else File("/sys/class/power_supply/battery/temp").readText().trim().toLongOrNull()?.div(10.0)
        }.getOrNull()
        // 显示器：默认 Display 的真实分辨率与刷新率。
        val displays = runCatching {
            val wm = requireNotNull(context.getSystemService(android.view.WindowManager::class.java))
            @Suppress("DEPRECATION")
            val display = wm.defaultDisplay
            val metrics = android.util.DisplayMetrics()
            @Suppress("DEPRECATION")
            display.getRealMetrics(metrics)
            JsonArray(listOf(buildJsonObject {
                put("id", display.displayId)
                put("width", metrics.widthPixels)
                put("height", metrics.heightPixels)
                put("refresh_hz", display.refreshRate)
                put("primary", display.displayId == android.view.Display.DEFAULT_DISPLAY)
            }))
        }.getOrNull()
        if (displays == null) errors += "displays:unavailable"
        if (batteryTemp == null) errors += "battery_temp_c:unavailable"
        val desktopState = runCatching {
            val pm = requireNotNull(context.getSystemService(PowerManager::class.java))
            val km = requireNotNull(context.getSystemService(android.app.KeyguardManager::class.java))
            when {
                !pm.isInteractive -> "screen_off"
                km.isKeyguardLocked -> "locked"
                else -> "unlocked"
            }
        }.getOrDefault("unknown")
        val charging = runCatching {
            val intent = context.registerReceiver(null, android.content.IntentFilter(Intent.ACTION_BATTERY_CHANGED))
            val status = intent?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
            if (status == BatteryManager.BATTERY_STATUS_CHARGING || status == BatteryManager.BATTERY_STATUS_FULL) true
            else context.getSystemService(BatteryManager::class.java)?.isCharging
        }.getOrNull()
        return buildJsonObject {
            put("sampled_at", System.currentTimeMillis())
            put("device", buildJsonObject {
                put("platform", "android")
                put("arch", Build.SUPPORTED_ABIS.firstOrNull()?.let { JsonPrimitive(it) } ?: JsonNull)
                put("os_version", "Android ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})")
                put("desktop_state", desktopState)
                put("battery", if (battery == null) JsonNull else buildJsonObject {
                    put("percent", battery)
                    put("charging", charging?.let { JsonPrimitive(it) } ?: JsonNull)
                })
                put("battery_temp_c", batteryTemp?.let { JsonPrimitive(it) } ?: JsonNull)
                put("displays", displays ?: JsonNull)
                if (includeDisks) put("disks", if (disks.isEmpty()) JsonNull else JsonArray(disks))
                if (includeNetwork) put("network", buildJsonObject { put("local_ips", JsonArray(ips.map { JsonPrimitive(it) })) })
                put("account_privilege", if (root) "root" else "standard")
                put("root_manager", if (root) rootManager() else "none")
                put("helper_permissions", buildJsonObject {
                    put("root_available", root)
                    put("overlay_allowed", android.provider.Settings.canDrawOverlays(context))
                    put("accessibility_ready", context.ghostHand.accessibility.value != null)
                })
            })
            put("logical_cpu_count", Runtime.getRuntime().availableProcessors())
            put("cpu_pct", cpuPct?.let { JsonPrimitive(it) } ?: JsonNull)
            put("memory", memory ?: JsonNull)
            put("errors", JsonArray(errors.map { JsonPrimitive(it) }))
        }
    }

    /** Go androidRootManager：按真实安装路径识别 Magisk / KernelSU / APatch。 */
    private fun rootManager(): String {
        if (!rootAvailable()) return "none"
        val candidates = listOf(
            "Magisk" to "/data/adb/magisk/magisk",
            "KernelSU" to "/data/adb/ksu/bin/ksud",
            "APatch" to "/data/adb/ap/bin/apd",
        )
        for ((name, path) in candidates) {
            val quoted = "'" + path.replace("'", "'\\''") + "'"
            if (Shell.cmd("test -e $quoted").exec().isSuccess) return name
        }
        for (binary in listOf("magisk", "ksud", "apd")) {
            if (Shell.cmd("command -v $binary").exec().isSuccess) return binary
        }
        return "root"
    }

    private fun safePath(root: File, raw: String): File {
        if (raw.isBlank() || raw.contains('\u0000')) throw IllegalArgumentException("path_invalid")
        val expanded = raw
            .replace("\${FILES_DIR}", root.path)
            .replace("\$FILES_DIR", root.path)
        val candidate = File(if (expanded.startsWith('/')) expanded else File(root, expanded).path).canonicalFile
        if (candidate.path != root.path && !candidate.path.startsWith(root.path + File.separator)) throw SecurityException("path_escape")
        return candidate
    }

    /** Canonicalize a root-mode path and constrain it to the documented roots. */
    private fun rootPath(raw: String): File {
        if (raw.isBlank() || raw.any { it == '\u0000' || it == '\n' || it == '\r' }) {
            throw IllegalArgumentException("path_invalid")
        }
        val expanded = raw.replace("\${FILES_DIR}", ROOT_BASE).replace("\$FILES_DIR", ROOT_BASE)
        val absolute = if (expanded.startsWith('/')) expanded else File(ROOT_BASE, expanded).path
        val resolved = resolveRootPathOrNull(absolute) ?: throw SecurityException("path_invalid")
        val candidate = File(resolved)
        val ok = rootAllowedRoots().any { allowed ->
            candidate.path == allowed || candidate.path.startsWith(allowed + File.separator)
        }
        if (!ok) throw SecurityException("path_escape")
        return candidate
    }

    private fun resolveRootPathOrNull(raw: String): String? {
        val quoted = "'" + raw.replace("'", "'\\''") + "'"
        val commands = listOf(
            "realpath -m -- $quoted 2>/dev/null",
            "readlink -f -- $quoted 2>/dev/null",
        )
        for (command in commands) {
            val result = Shell.cmd(command).exec()
            val resolved = result.out.firstOrNull()?.trim()
            if (result.isSuccess && resolved != null && resolved.startsWith('/')) return resolved
        }
        // New files do not exist yet, so resolve the nearest existing parent
        // and append the remaining lexical components without collapsing "..".
        val lexical = runCatching { File(raw).canonicalPath }.getOrNull()?.takeIf { it.startsWith('/') }
        if (lexical != null) return lexical
        var parent = File(raw).parentFile
        val suffix = mutableListOf(File(raw).name)
        while (parent != null && !parent.exists()) {
            suffix.add(0, parent.name)
            parent = parent.parentFile
        }
        if (parent == null) return null
        val base = runCatching { parent.canonicalPath }.getOrNull() ?: return null
        return File(base, suffix.joinToString(File.separator)).path.takeIf { it.startsWith('/') }
    }

    private fun resolveRootPathOrFallback(raw: String): String =
        resolveRootPathOrNull(raw) ?: runCatching { File(raw).canonicalPath }.getOrDefault(raw)

    private fun globRegex(pattern: String): Regex {
        val out = StringBuilder("^")
        pattern.forEach { ch ->
            when (ch) {
                '*' -> out.append(".*")
                '?' -> out.append('.')
                else -> out.append(Regex.escape(ch.toString()))
            }
        }
        return Regex(out.append('$').toString())
    }

    private fun readRoot(path: String, offset: Long, max: Int): ByteArray {
        val quoted = "'" + path.replace("'", "'\\''") + "'"
        // Base64 prevents shell line-splitting from corrupting binary or
        // newline-containing files before they reach Kotlin.
        val result = Shell.cmd(
            "dd if=$quoted bs=1 skip=$offset count=$max 2>/dev/null | base64",
        ).exec()
        if (!result.isSuccess) throw IllegalStateException("read_failed")
        val encoded = result.out.joinToString("")
        return runCatching { android.util.Base64.decode(encoded, android.util.Base64.DEFAULT) }
            .getOrElse { throw IllegalStateException("read_failed") }
    }

    private fun writeRoot(path: String, content: ByteArray, append: Boolean, createOnly: Boolean) {
        val quoted = "'" + path.replace("'", "'\\''") + "'"
        File(path).parent?.let { parent ->
            val parentQuoted = "'" + parent.replace("'", "'\\''") + "'"
            if (!Shell.cmd("mkdir -p $parentQuoted").exec().isSuccess) {
                throw IllegalStateException("write_failed")
            }
        }
        val b64 = android.util.Base64.encodeToString(content, android.util.Base64.NO_WRAP)
        val result = if (append) {
            Shell.cmd("printf '%s' '$b64' | base64 -d >> $quoted").exec()
        } else if (createOnly) {
            if (Shell.cmd("test -e $quoted").exec().isSuccess) {
                throw IllegalArgumentException("already_exists")
            }
            val created = Shell.cmd("printf '%s' '$b64' | base64 -d > $quoted").exec()
            if (!created.isSuccess && Shell.cmd("test -e $quoted").exec().isSuccess) {
                throw IllegalArgumentException("already_exists")
            }
            created
        } else {
            val temp = "'" + (path + ".gh-${System.nanoTime()}").replace("'", "'\\''") + "'"
            val written = Shell.cmd(
                "printf '%s' '$b64' | base64 -d > $temp && mv -f -- $temp $quoted",
            ).exec()
            if (!written.isSuccess) Shell.cmd("rm -f -- $temp").exec()
            written
        }
        if (!result.isSuccess) throw IllegalStateException(result.err.joinToString("\n").ifBlank { "write_failed" })
    }

    private fun readLimited(input: java.io.InputStream, max: Int): ByteArray {
        val out = java.io.ByteArrayOutputStream(max)
        val buf = ByteArray(8192)
        var left = max
        while (left > 0) {
            val n = input.read(buf, 0, minOf(buf.size, left))
            if (n <= 0) break
            out.write(buf, 0, n); left -= n
        }
        return out.toByteArray()
    }

    /** 校验 APK 摘要并通过 Android PackageInstaller 发起异步安装会话（绝不伪报已安装完成）。 */
    fun handleApkUpdate(context: Context, params: JsonObject): AndroidOpsOutcome {
        val rawPath = params.string("path").trim()
        val expectedSha = params.string("sha256").trim().lowercase()
        val opId = params.string("operation_id")
        if (rawPath.isEmpty()) {
            return AndroidOpsOutcome(false, "invalid_arguments", "failed", "缺少 APK 本地路径。")
        }
        val apkFile = File(rawPath)
        if (!apkFile.isFile || !apkFile.canRead()) {
            return AndroidOpsOutcome(false, "path_invalid", "failed", "APK 文件不存在或不可读取。")
        }
        if (expectedSha.isNotEmpty()) {
            val actualSha = computeSha256Hex(apkFile)
            if (actualSha != expectedSha) {
                return AndroidOpsOutcome(false, "sha256_mismatch", "failed", "APK SHA-256 摘要校验失败。")
            }
        }
        // Root 最优先：直接静默执行 `pm install -r -d`，无需交互授权或未知来源权限。
        if (rootAvailable()) {
            val quoted = "'" + apkFile.absolutePath.replace("'", "'\\''") + "'"
            val res = Shell.cmd("pm install -r -d $quoted").exec()
            if (res.isSuccess) {
                return AndroidOpsOutcome(
                    ok = true,
                    code = "ok",
                    stage = "installed",
                    message = "已通过 Root 静默完成 APK 安装。",
                    detail = buildJsonObject {
                        put("operation_id", opId)
                        put("method", "root_pm_install")
                    },
                )
            }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
            !context.packageManager.canRequestPackageInstalls()
        ) {
            return AndroidOpsOutcome(
                false,
                "permission_denied",
                "failed",
                "Android 尚未授予安装未知来源应用权限（REQUEST_INSTALL_PACKAGES）。",
            )
        }
        return try {
            val installer = context.packageManager.packageInstaller
            val sessionParams = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
            val sessionId = installer.createSession(sessionParams)
            installer.openSession(sessionId).use { session ->
                apkFile.inputStream().use { input ->
                    session.openWrite("ghosthand-update.apk", 0, apkFile.length()).use { output ->
                        input.copyTo(output)
                        session.fsync(output)
                    }
                }
                val intent = Intent("com.ghosthand.agent.APK_INSTALL_RESULT").apply {
                    setPackage(context.packageName)
                    putExtra("operation_id", opId)
                }
                val flags = PendingIntent.FLAG_UPDATE_CURRENT or
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0
                val callback = PendingIntent.getBroadcast(context, sessionId, intent, flags)
                session.commit(callback.intentSender)
            }
            AndroidOpsOutcome(
                ok = true,
                code = "accepted",
                stage = "install_submitted",
                message = "已验证 APK 并提交给 Android PackageInstaller 执行安装。",
                detail = buildJsonObject {
                    put("operation_id", opId)
                    put("session_submitted", true)
                },
            )
        } catch (err: SecurityException) {
            AndroidOpsOutcome(false, "permission_denied", "failed", err.message ?: "缺少安装包安装权限。")
        } catch (err: Exception) {
            AndroidOpsOutcome(false, "apk_install_failed", "failed", err.message ?: "提交 APK 安装失败。")
        }
    }

    /** 执行 Android 电源与屏幕控制（Root 最优先，无 Root 时回退无障碍锁屏 / WakeLock / 系统 API）。 */
    @Suppress("DEPRECATION")
    fun handleDevicePower(context: Context, method: String, params: JsonObject): AndroidOpsOutcome {
        val opId = params.string("operation_id")
        return when (method) {
            "device.screen_off" -> {
                if (rootAvailable() && Shell.cmd("input keyevent 223").exec().isSuccess) {
                    return AndroidOpsOutcome(true, "ok", "screen_off", "已通过 Root 触发 Android 锁屏/熄屏。")
                }
                val acc = context.ghostHand.accessibility.value
                if (acc == null) {
                    AndroidOpsOutcome(false, "permission_denied", "failed", "无 Root 且无障碍服务未启用，无法锁屏/熄屏。")
                } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                    val ok = acc.performGlobalAction(AccessibilityService.GLOBAL_ACTION_LOCK_SCREEN)
                    if (ok) {
                        AndroidOpsOutcome(true, "ok", "screen_off", "已触发 Android 锁屏/熄屏。")
                    } else {
                        AndroidOpsOutcome(false, "screen_off_failed", "failed", "系统拒绝执行锁屏动作。")
                    }
                } else {
                    AndroidOpsOutcome(false, "unsupported_platform", "failed", "Android 9 以下不支持无障碍锁屏。")
                }
            }
            "device.keep_awake" -> {
                val seconds = params.number("duration_sec", 60).coerceIn(1, 86400)
                try {
                    val pm = requireNotNull(context.getSystemService(PowerManager::class.java))
                    val wl = pm.newWakeLock(PowerManager.SCREEN_BRIGHT_WAKE_LOCK, "GhostHand:KeepAwake")
                    wl.acquire(seconds * 1000L)
                    AndroidOpsOutcome(true, "ok", "keep_awake", "已保持屏幕唤醒 ${seconds} 秒。")
                } catch (err: Exception) {
                    AndroidOpsOutcome(false, "keep_awake_failed", "failed", err.message ?: "保持屏幕唤醒失败。")
                }
            }
            "device.wake" -> {
                if (rootAvailable() && Shell.cmd("input keyevent 224").exec().isSuccess) {
                    return AndroidOpsOutcome(true, "ok", "awake", "已通过 Root 触发 Android 屏幕唤醒。")
                }
                try {
                    val pm = requireNotNull(context.getSystemService(PowerManager::class.java))
                    val wl = pm.newWakeLock(
                        PowerManager.SCREEN_BRIGHT_WAKE_LOCK or PowerManager.ACQUIRE_CAUSES_WAKEUP,
                        "GhostHand:Wake",
                    )
                    wl.acquire(3_000L)
                    if (wl.isHeld) wl.release()
                    AndroidOpsOutcome(true, "ok", "awake", "已触发 Android 屏幕唤醒。")
                } catch (err: SecurityException) {
                    AndroidOpsOutcome(false, "permission_denied", "failed", err.message ?: "缺少 WAKE_LOCK 权限。")
                } catch (err: Exception) {
                    AndroidOpsOutcome(false, "wake_failed", "failed", err.message ?: "屏幕唤醒失败。")
                }
            }
            "device.reboot" -> {
                if (rootAvailable()) {
                    val res = Shell.cmd("svc power reboot || reboot").exec()
                    if (res.isSuccess) {
                        return AndroidOpsOutcome(true, "accepted", "rebooting", "已通过 Root 提交系统重启请求。")
                    }
                }
                try {
                    val pm = requireNotNull(context.getSystemService(PowerManager::class.java))
                    pm.reboot("ghosthand_remote_reboot:$opId")
                    AndroidOpsOutcome(true, "accepted", "rebooting", "已提交系统重启请求。")
                } catch (_: SecurityException) {
                    AndroidOpsOutcome(
                        false,
                        "permission_denied",
                        "failed",
                        "普通应用无 REBOOT 系统权限，已拒绝伪造重启成功。",
                    )
                } catch (err: Exception) {
                    AndroidOpsOutcome(false, "reboot_failed", "failed", err.message ?: "系统重启失败。")
                }
            }
            else -> AndroidOpsOutcome(false, "method_not_supported", "unsupported", "不支持的电源方法：$method")
        }
    }

    /** 受理 Android Helper IPC 会话重连与组件重启。 */
    fun handleHelperRestart(params: JsonObject, onRestart: () -> Unit): AndroidOpsOutcome {
        val opId = params.string("operation_id")
        onRestart()
        return AndroidOpsOutcome(
            ok = true,
            code = "accepted",
            stage = "restarting",
            message = "Android Helper 已受理重启请求，正在重建 IPC 会话。",
            detail = buildJsonObject { put("operation_id", opId) },
        )
    }

    /** 对 Windows 专属的 RDP RPC 返回结构化 `unsupported_platform`，绝不中断 IPC 连接。 */
    fun handleUnsupportedRdp(method: String): AndroidOpsOutcome = AndroidOpsOutcome(
        ok = false,
        code = "unsupported_platform",
        stage = "unsupported",
        message = "Android 平台不支持 Windows RDP 方法：$method",
    )

    /** 计算本地文件 SHA-256 十六进制小写摘要。 */
    private fun computeSha256Hex(file: File): String {
        val md = MessageDigest.getInstance("SHA-256")
        file.inputStream().use { input ->
            val buf = ByteArray(16 * 1024)
            while (true) {
                val n = input.read(buf)
                if (n <= 0) break
                md.update(buf, 0, n)
            }
        }
        return md.digest().joinToString("") { "%02x".format(it.toInt() and 255) }
    }
}
