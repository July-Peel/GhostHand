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
import java.io.File
import java.security.MessageDigest
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * 提供 Android 原生客户端真实支持的方法/工具声明以及运维 RPC 执行逻辑。
 */
internal object AndroidOpsHandlers {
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
            "device.screen_off",
            "rdp.preflight",
            "rdp.unlock",
            "rdp.lock",
        ).map { JsonPrimitive(it) },
    )

    /** 按当前无障碍服务与系统版本真实返回可执行 MCP 工具列表，绝不虚报桌面/浏览器/终端能力。 */
    fun supportedMcpTools(accessibilityReady: Boolean): JsonArray {
        val tools = mutableListOf(
            "fs.list", "fs.read", "fs.write", "shell.exec", "script.run", "process.list", "process.manage",
            "device.get_status",
        )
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
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            tools.add("screen.observe")
        }
        return JsonArray(tools.map { JsonPrimitive(it) })
    }

    /** Execute Android file tools inside the app-private roots only. */
    fun handleFileTool(context: Context, tool: String, args: JsonObject): JsonObject {
        val root = context.filesDir.canonicalFile
        val target = safePath(root, args.string("path"))
        return when (tool) {
            "fs.list" -> {
                val limit = args.number("limit", 200).coerceIn(1, 500)
                val recursive = args.boolean("recursive")
                val entries = mutableListOf<JsonObject>()
                fun visit(dir: File) {
                    if (entries.size >= limit) return
                    dir.listFiles()?.sortedBy { it.name }?.forEach { file ->
                        if (entries.size >= limit) return@forEach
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
                if (!target.isFile) throw IllegalArgumentException("path_invalid")
                val max = args.number("max_bytes", 64 * 1024).coerceIn(1, 64 * 1024)
                val offset = args.number("offset", 0).coerceAtLeast(0)
                val bytes = target.inputStream().use { input ->
                    input.skip(offset.toLong()); readLimited(input, max)
                }
                if (bytes.any { it == 0.toByte() }) throw IllegalArgumentException("binary_file")
                buildJsonObject { put("path", target.canonicalPath); put("content", bytes.toString(Charsets.UTF_8)); put("bytes_read", bytes.size); put("offset", offset); put("next_offset", offset + bytes.size); put("truncated", target.length() > offset + bytes.size) }
            }
            "fs.write" -> {
                val content = args.string("content").toByteArray(Charsets.UTF_8)
                if (content.size > 2 * 1024 * 1024) throw IllegalArgumentException("size_limit")
                if (args.boolean("create_only") && target.exists()) throw IllegalArgumentException("already_exists")
                target.parentFile?.mkdirs()
                val append = args.boolean("append") || args.string("mode").equals("append", ignoreCase = true)
                if (append) {
                    target.outputStream(append = true).use { it.write(content) }
                } else {
                    val tmp = File(target.parentFile, ".${target.name}.tmp-${System.nanoTime()}")
                    try {
                        tmp.outputStream().use { it.write(content) }
                        if (!tmp.renameTo(target)) throw IllegalStateException("write_failed")
                    } finally { if (tmp.exists()) tmp.delete() }
                }
                buildJsonObject { put("path", target.canonicalPath); put("bytes_written", content.size); put("mode", if (append) "append" else "overwrite") }
            }
            else -> throw IllegalArgumentException("method_not_supported")
        }
    }

    /** Android command execution is deliberately allowlisted and never invokes a shell parser. */
    fun handleCommandTool(tool: String, args: JsonObject): JsonObject {
        if (tool == "process.manage") return buildJsonObject { put("error", "permission_denied"); put("code", "permission_denied") }
        val raw = if (tool == "script.run") args.string("content").ifBlank { args.string("script") } else args.string("command")
        val parts = raw.trim().split(Regex("\\s+")).filter { it.isNotEmpty() }
        val allowed = setOf("id", "getprop", "uname", "pwd", "date")
        if (parts.isEmpty() || parts.first() !in allowed || parts.any { it.any { c -> c in ";&|><`$" } }) throw IllegalArgumentException("command_not_allowed")
        val process = ProcessBuilder(parts).redirectErrorStream(false).start()
        val stdout = readLimited(process.inputStream, 64 * 1024).toString(Charsets.UTF_8)
        val stderr = readLimited(process.errorStream, 64 * 1024).toString(Charsets.UTF_8)
        process.waitFor()
        return buildJsonObject { put("exit_code", process.exitValue()); put("stdout", stdout); put("stderr", stderr); put("truncated", false); put("platform", "android") }
    }

    fun handleProcessList(context: Context, args: JsonObject): JsonObject {
        val manager = context.getSystemService(ActivityManager::class.java)
        val rows = manager?.runningAppProcesses.orEmpty().take(args.number("limit", 100).coerceIn(1, 300)).map {
            buildJsonObject { put("pid", it.pid); put("name", it.processName); put("importance", it.importance); put("cpu_pct", JsonNull) }
        }
        return buildJsonObject { put("processes", JsonArray(rows)); put("count", rows.size); put("source", "ActivityManager") }
    }

    fun deviceStatus(context: Context): JsonObject {
        val battery = context.getSystemService(BatteryManager::class.java)
            ?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)?.takeIf { it in 0..100 }
        val stat = StatFs(context.filesDir.path)
        val ips = runCatching { Collections.list(NetworkInterface.getNetworkInterfaces()).flatMap { Collections.list(it.inetAddresses) }.filter { !it.isLoopbackAddress }.map { it.hostAddress.orEmpty() }.filter { it.isNotBlank() } }.getOrDefault(emptyList())
        return buildJsonObject {
            put("platform", "android"); put("api_level", Build.VERSION.SDK_INT); put("battery_pct", battery ?: -1)
            put("storage", buildJsonObject { put("path", context.filesDir.canonicalPath); put("total_bytes", stat.blockCountLong * stat.blockSizeLong); put("free_bytes", stat.availableBlocksLong * stat.blockSizeLong) })
            put("network", buildJsonObject { put("local_ips", JsonArray(ips.map(::JsonPrimitive))) }); put("sampled_at", System.currentTimeMillis())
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
