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
import kotlinx.serialization.json.put

/**
 * 提供 Android 原生客户端真实支持的方法/工具声明以及运维 RPC 执行逻辑。
 */
internal object AndroidOpsHandlers {
    private const val ROOT_BASE = "/data/adb/ghosthand"
    @Volatile
    private var cachedRootAvailable: Boolean? = null
    @Volatile
    private var cachedRootAllowedRoots: List<String>? = null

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

    /** True only after libsu has a root shell; never inferred from package flags. */
    fun rootAvailable(forceRefresh: Boolean = false): Boolean {
        val cached = cachedRootAvailable
        if (!forceRefresh && cached != null) return cached
        val available = runCatching {
            val shell = Shell.getShell()
            shell.isRoot && Shell.cmd("id -u").exec().let { it.isSuccess && it.out.any { line -> line.trim() == "0" } }
        }.getOrDefault(false)
        if (forceRefresh && cached != available) cachedRootAllowedRoots = null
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

    /** 按当前无障碍服务与系统版本真实返回可执行 MCP 工具列表，绝不虚报桌面/浏览器/终端能力。 */
    fun supportedMcpTools(accessibilityReady: Boolean): JsonArray {
        val tools = mutableListOf("device.get_status")
        val rootReady = rootAvailable()
        if (rootReady) {
            tools += listOf(
                "fs.list", "fs.read", "fs.write", "shell.exec", "script.run",
                "process.list", "process.manage",
            )
        }
        if (accessibilityReady) tools += listOf(
            "ui.inspect",
            "ui.click",
            "ui.input_text",
            "ui.scroll_swipe",
            "ui.press_key",
            "ui.wait_for",
            "app.launch",
            "clipboard.manage",
            "device.power_screen",
        )
        // `screen.observe` 由无障碍服务截图实现（Android 11+ takeScreenshot），
        // 与 Root 无关，因此只依赖无障碍就绪状态。
        if (accessibilityReady && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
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
                val max = args.number("max_bytes", 64 * 1024).coerceIn(1, 64 * 1024)
                val canonicalLines = args["offset_line"] != null || args["max_lines"] != null
                val offsetLine = args.number("offset_line", 1).coerceAtLeast(1)
                val maxLines = args.number("max_lines", 1000).coerceIn(1, 1000)
                val offset = args.number("offset", 0).coerceAtLeast(0)
                val bytes = if (rootMode) readRoot(target.path, offset.toLong(), max)
                else target.inputStream().use { input ->
                    input.skip(offset.toLong()); readLimited(input, max)
                }
                if (bytes.any { it == 0.toByte() }) throw IllegalArgumentException("binary_file")
                val truncatedBytes = if (rootMode) {
                    bytes.size >= max && readRoot(target.path, offset.toLong() + bytes.size, 1).isNotEmpty()
                } else {
                    target.length() > offset + bytes.size
                }
                val text = bytes.toString(Charsets.UTF_8)
                if (canonicalLines) {
                    val all = text.split('\n')
                    val start = (offsetLine - 1).coerceAtMost(all.size)
                    val selected = all.drop(start).take(maxLines).joinToString("\n")
                    val hasMore = start + maxLines < all.size || truncatedBytes
                    buildJsonObject {
                        put("path", if (rootMode) target.path else target.canonicalPath)
                        put("content", selected)
                        put("bytes_read", selected.toByteArray(Charsets.UTF_8).size)
                        put("offset_line", offsetLine)
                        put("next_offset", offsetLine + selected.count { it == '\n' } + if (selected.isNotEmpty()) 1 else 0)
                        put("truncated", hasMore)
                    }
                } else {
                    buildJsonObject { put("path", if (rootMode) target.path else target.canonicalPath); put("content", text); put("bytes_read", bytes.size); put("offset", offset); put("next_offset", offset + bytes.size); put("truncated", truncatedBytes) }
                }
            }
            "fs.write" -> {
                val content = args.string("content").toByteArray(Charsets.UTF_8)
                if (content.size > 2 * 1024 * 1024) throw IllegalArgumentException("size_limit")
                if (!rootMode && args.boolean("create_only") && target.exists()) throw IllegalArgumentException("already_exists")
                val append = args.boolean("append") || args.string("mode").equals("append", ignoreCase = true)
                if (rootMode) {
                    writeRoot(target.path, content, append, args.boolean("create_only"))
                } else if (append) {
                    target.parentFile?.mkdirs()
                    target.outputStream(append = true).use { it.write(content) }
                } else {
                    target.parentFile?.mkdirs()
                    val tmp = File(target.parentFile, ".${target.name}.tmp-${System.nanoTime()}")
                    try {
                        tmp.outputStream().use { it.write(content) }
                        if (!tmp.renameTo(target)) throw IllegalStateException("write_failed")
                    } finally { if (tmp.exists()) tmp.delete() }
                }
                buildJsonObject { put("path", if (rootMode) target.path else target.canonicalPath); put("bytes_written", content.size); put("mode", if (append) "append" else "overwrite") }
            }
            else -> throw IllegalArgumentException("method_not_supported")
        }
    }

    /** Android command execution is deliberately allowlisted and never invokes a shell parser. */
    fun handleCommandTool(tool: String, args: JsonObject): JsonObject {
        if (tool == "process.manage") return handleProcessManage(args)
        if (!rootAvailable()) throw IllegalStateException("root_unavailable")
        val runAs = args.string("run_as").ifBlank { "current" }
        if (!runAs.equals("current", ignoreCase = true)) throw IllegalStateException("E_CAP_UNSUPPORTED")
        val timeout = args.number("timeout_sec", 30).coerceIn(1, 300)
        val cwd = args.string("cwd").let { if (it.isBlank()) "" else rootPath(it).path }
        val raw = if (tool == "script.run") args.string("content").ifBlank { args.string("script") } else args.string("command")
        if (raw.length > 64 * 1024) throw IllegalArgumentException("size_limit")
        if (tool == "shell.exec" || tool == "script.run") {
            val result = if (tool == "script.run") {
                val b64 = android.util.Base64.encodeToString(raw.toByteArray(Charsets.UTF_8), android.util.Base64.NO_WRAP)
                val prefix = if (cwd.isBlank()) "" else "cd -- '" + cwd.replace("'", "'\\''") + "' && "
                Shell.cmd("timeout ${timeout}s /system/bin/sh -c \"$prefix printf '%s' '$b64' | base64 -d | /system/bin/sh\"").exec()
            } else {
                val command = if (cwd.isBlank()) raw else "cd -- '" + cwd.replace("'", "'\\''") + "' && " + raw
                Shell.cmd("timeout ${timeout}s /system/bin/sh -c '" + command.replace("'", "'\\''") + "'").exec()
            }
            return buildJsonObject {
                put("exit_code", if (result.isSuccess) 0 else 1)
                put("stdout", result.out.joinToString("\n").take(64 * 1024))
                put("stderr", result.err.joinToString("\n").take(64 * 1024))
                put("truncated", false)
                put("platform", "android")
                put("requested_run_as", runAs)
                put("actual_run_as", "root")
                put("timed_out", result.err.any { it.contains("124") })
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

    private fun handleProcessManage(args: JsonObject): JsonObject {
        if (!rootAvailable()) throw IllegalStateException("E_CAP_UNSUPPORTED")
        val action = args.string("action").ifBlank { "kill" }
        val pid = args.number("pid", 0)
        if (action !in setOf("kill", "kill_tree", "terminate") || pid <= 1) {
            throw IllegalArgumentException("E_TOOL_ARGUMENTS")
        }
        val pids = if (action == "kill_tree") processTree(pid) else listOf(pid)
        var success: Boolean
        var remaining = emptyList<Int>()
        if (action == "kill_tree") {
            pids.asReversed().forEach { target -> Shell.cmd("kill -TERM $target").exec() }
            Thread.sleep(150)
            remaining = pids.filter { target -> Shell.cmd("test -d /proc/$target").exec().isSuccess }
            remaining.asReversed().forEach { target -> Shell.cmd("kill -KILL $target").exec() }
            Thread.sleep(50)
            remaining = remaining.filter { target -> Shell.cmd("test -d /proc/$target").exec().isSuccess }
            success = remaining.isEmpty()
        } else {
            val signal = if (action == "kill") "-KILL" else "-TERM"
            success = Shell.cmd("kill $signal $pid").exec().isSuccess
        }
        return buildJsonObject {
            put("action", action)
            put("pid", pid)
            put("target_pids", JsonArray(pids.map { JsonPrimitive(it) }))
            put("remaining_pids", JsonArray(remaining.map { JsonPrimitive(it) }))
            put("new_state", if (success) "terminated" else "failed")
            put("exit_code", if (success) 0 else 1)
        }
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
        if (rootAvailable()) {
            val rows = processTable(pidColumnsOnly = false).take(limit).map { (pid, parent) ->
                buildJsonObject {
                    put("pid", pid)
                    put("ppid", parent)
                    put("user", JsonNull)
                    put("state", JsonNull)
                    put("name", processName(pid))
                }
            }
            return buildJsonObject { put("processes", JsonArray(rows)); put("count", rows.size); put("source", "root") }
        }
        val manager = context.getSystemService(ActivityManager::class.java)
        val rows = manager?.runningAppProcesses.orEmpty().take(limit).map {
            buildJsonObject { put("pid", it.pid); put("name", it.processName); put("importance", it.importance); put("cpu_pct", JsonNull) }
        }
        return buildJsonObject { put("processes", JsonArray(rows)); put("count", rows.size); put("source", "ActivityManager") }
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

    fun deviceStatus(context: Context): JsonObject {
        val battery = context.getSystemService(BatteryManager::class.java)
            ?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)?.takeIf { it in 0..100 }
        val errors = mutableListOf<String>()
        val stat = runCatching { StatFs(context.filesDir.path) }.getOrNull()
        if (stat == null) errors += "disks:unavailable"
        val ips = runCatching { Collections.list(NetworkInterface.getNetworkInterfaces()).flatMap { Collections.list(it.inetAddresses) }.filter { !it.isLoopbackAddress }.map { it.hostAddress.orEmpty() }.filter { it.isNotBlank() } }
            .getOrElse {
                errors += "network:unavailable"
                emptyList()
            }
        if (battery == null) errors += "battery:unavailable"
        return buildJsonObject {
            put("sampled_at", System.currentTimeMillis())
            put("device", buildJsonObject {
                put("platform", "android")
                put("arch", Build.SUPPORTED_ABIS.firstOrNull()?.let { JsonPrimitive(it) } ?: JsonNull)
                put("os_version", "Android ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})")
                put("desktop_state", "unknown")
                put("battery", if (battery == null) JsonNull else buildJsonObject {
                    put("percent", battery)
                    put("charging", runCatching {
                        val bm = context.getSystemService(BatteryManager::class.java)
                        bm?.isCharging
                    }.getOrNull()?.let { JsonPrimitive(it) } ?: JsonNull)
                })
                put("displays", JsonNull)
                put("disks", if (stat == null) JsonNull else buildJsonArray {
                    add(buildJsonObject {
                        put("path", context.filesDir.canonicalPath)
                        put("total_bytes", stat.blockCountLong * stat.blockSizeLong)
                        put("free_bytes", stat.availableBlocksLong * stat.blockSizeLong)
                        put("used_bytes", (stat.blockCountLong - stat.availableBlocksLong) * stat.blockSizeLong)
                    })
                })
                put("network", buildJsonObject { put("local_ips", JsonArray(ips.map { JsonPrimitive(it) })) })
                put("account_privilege", if (rootAvailable()) "root" else "standard")
                put("helper_permissions", buildJsonObject { put("root_available", rootAvailable()) })
            })
            put("errors", JsonArray(errors.map { JsonPrimitive(it) }))
        }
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
        File(path).parent?.path?.let { parent ->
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

    /** 执行 Android 电源与屏幕控制（熄屏使用无障碍锁屏、亮屏尝试唤醒锁、重启校验系统权限）。 */
    @Suppress("DEPRECATION")
    fun handleDevicePower(context: Context, method: String, params: JsonObject): AndroidOpsOutcome {
        val opId = params.string("operation_id")
        return when (method) {
            "device.screen_off" -> {
                val acc = context.ghostHand.accessibility.value
                if (acc == null) {
                    AndroidOpsOutcome(false, "permission_denied", "failed", "无障碍服务未启用，无法锁屏/熄屏。")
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
                val seconds = params.number("duration_sec", 300).coerceIn(1, 3600)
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
