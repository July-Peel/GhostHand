package com.ghosthand.agent

import android.content.Context
import com.ghosthand.agent.ipc.AndroidOpsHandlers
import com.ghosthand.agent.ipc.string
import com.topjohnwu.superuser.Shell
import java.io.File
import java.net.URI
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.*

internal data class Pairing(
    val server: String = "",
    val key: String = "",
    val fingerprint: String = "",
    val name: String = "",
    val group: String = "",
) {
    fun json(): JsonObject {
        val origin = server.trim().trimEnd('/')
        val uri = URI(origin)
        require(uri.host != null && uri.userInfo == null && uri.path.isNullOrEmpty() &&
            uri.rawQuery == null && uri.rawFragment == null) { "控制端地址必须是完整的 HTTPS 源地址" }
        require(uri.scheme == "https" || uri.scheme == "http" &&
            uri.host.lowercase() in setOf("localhost", "127.0.0.1", "[::1]", "::1")) { "控制端需要使用 HTTPS" }
        require(key.trim().isNotEmpty() && key.length <= 512) { "请输入有效的设备接入密钥" }
        val pin = fingerprint.trim().replace(":", "").lowercase()
        require(pin.isEmpty() || Regex("[a-f0-9]{64}").matches(pin) && uri.scheme == "https") {
            "证书指纹必须是 64 位 SHA-256 十六进制字符串"
        }
        require(name.length <= 64 && group.length <= 64) { "名称和分组最长为 64 个字符" }
        return buildJsonObject {
            put("server", origin)
            put("key", key.trim())
            put("fingerprint", pin)
            put("name", name.trim())
            put("group", group.trim())
        }
    }

    companion object {
        fun scan(text: String): Pairing {
            require(text.length <= 8192) { "二维码内容过长" }
            val payload = Json.parseToJsonElement(text).jsonObject
            return Pairing(payload.string("server"), payload.string("key"), payload.string("fingerprint"),
                payload.string("name"), payload.string("group")).also { it.json() }
        }
    }
}

internal data class RootStatus(
    val root: Boolean,
    val installed: Boolean = false,
    val snapshot: JsonObject? = null,
    val capabilitiesIncomplete: Boolean = false,
)

internal class RootSetup(private val context: Context) {
    private val base = "/data/adb/ghosthand"

    suspend fun status(retryDenied: Boolean = false): RootStatus = withContext(Dispatchers.IO) {
        if (!AndroidOpsHandlers.rootAvailable(forceRefresh = true, retryDenied = retryDenied)) {
            return@withContext RootStatus(
                root = false,
                capabilitiesIncomplete = AndroidOpsHandlers.rootCapabilitiesIncomplete(),
            )
        }
        val output = Shell.cmd("test -x $base/bin/ghosthand-core && echo installed; cat $base/run/status.json 2>/dev/null")
            .exec().out
        val snapshot = output.firstOrNull { it.startsWith("{") }?.let {
            runCatching { Json.parseToJsonElement(it).jsonObject }.getOrNull()
        }
        RootStatus(true, "installed" in output, snapshot)
    }

    suspend fun install() = withContext(Dispatchers.IO) {
        requireRoot()
        val zip = File.createTempFile("ghosthand-module-", ".zip", context.cacheDir)
        try {
            context.assets.open("ghosthand-module.zip").use { input ->
                zip.outputStream().use { output -> input.copyTo(output) }
            }
            val path = quote(zip.absolutePath)
            runRoot("""
                if command -v magisk >/dev/null 2>&1; then
                    magisk --install-module $path
                elif [ -x /data/adb/ksu/bin/ksud ]; then
                    /data/adb/ksu/bin/ksud module install $path
                elif [ -x /data/adb/ap/bin/apd ]; then
                    /data/adb/ap/bin/apd module install $path
                elif [ -x /data/adb/apd ]; then
                    /data/adb/apd module install $path
                elif command -v ksud >/dev/null 2>&1; then
                    ksud module install $path
                elif command -v apd >/dev/null 2>&1; then
                    apd module install $path
                else
                    printf '%s\n' '找不到 Magisk、KernelSU 或 APatch。' >&2
                    exit 1
                fi
                test -x $base/bin/ghosthand-core
                /system/bin/sh $base/module/action.sh
            """.trimIndent())
        } finally {
            zip.delete()
        }
    }

    suspend fun pair(pairing: Pairing) = withContext(Dispatchers.IO) {
        val config = quote(pairing.json().toString())
        runRoot("""
            test -x $base/bin/ghosthand-core || { printf '%s\n' '请先安装核心模块。' >&2; exit 1; }
            umask 077
            tmp=${'$'}(mktemp $base/.config.XXXXXX)
            trap 'rm -f -- "${'$'}tmp"' EXIT
            printf '%s' $config > "${'$'}tmp"
            chmod 600 "${'$'}tmp"
            mv -f "${'$'}tmp" $base/config.json
            /system/bin/sh $base/module/action.sh
        """.trimIndent())
    }

    suspend fun enableAccessibility() = withContext(Dispatchers.IO) {
        runRoot("$base/bin/ghosthand-core --enable-android-accessibility")
    }

    private fun requireRoot() {
        val ok = AndroidOpsHandlers.rootAvailable(forceRefresh = true, retryDenied = true)
        check(ok) {
            if (AndroidOpsHandlers.rootCapabilitiesIncomplete()) {
                "已获得 uid=0 但 Root Capabilities 不完整（CapEff 缺失）。请在 KernelSU / Magisk / APatch 管理器中将 GhostHand 超级用户配置改为「默认」，然后刷新状态。"
            } else {
                "请在 Root 管理器中授权 GhostHand，然后刷新状态"
            }
        }
    }

    private fun runRoot(command: String) {
        requireRoot()
        val out = mutableListOf<String>()
        val err = mutableListOf<String>()
        val result = Shell.cmd("(set -e\n$command\n)").to(out, err).exec()
        check(result.isSuccess) {
            (err + out).filter { it.isNotBlank() }.takeLast(8).joinToString("\n")
                .ifBlank { "Root 操作失败（exit=${result.code}）" }
        }
    }

    private fun quote(value: String) = "'" + value.replace("'", "'\\''") + "'"
}
