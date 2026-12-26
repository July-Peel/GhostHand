package com.ghosthand.agent.ipc

import android.content.Context
import android.net.LocalSocket
import android.net.LocalSocketAddress
import com.ghosthand.agent.BuildConfig
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.EOFException
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.net.InetSocketAddress
import java.net.Socket
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import kotlinx.serialization.json.*

internal class CoreIpcClient private constructor(
    private val socket: Closeable,
    input: InputStream,
    private val output: OutputStream,
) : Closeable {
    private val reader = BufferedInputStream(input)
    var idleHeartbeatMillis = 10_000L
        private set
    var screenOffHeartbeatMillis = 10_000L
        private set
    var accessibilityHeartbeat = false
        private set
    var coreVersion = ""
        private set
    var online: Boolean? = null
        private set
    private var registeredReady = false
    private var registeredRoot: Boolean? = null
    private var registeredAccessibilityReady: Boolean? = null
    private var registrationNonce: String? = null
    private var registrationReady: Boolean? = null
    private var refreshRequestId = 1

    fun read(): JsonObject {
        val frame = ByteArrayOutputStream()
        while (true) {
            val value = reader.read()
            if (value == -1) throw EOFException("Core 关闭了 IPC 连接")
            if (value == 10) break
            if (frame.size() >= 320 * 1024) throw IllegalStateException("IPC frame exceeds limit")
            frame.write(value)
        }
        val payload = Json.parseToJsonElement(frame.toString(Charsets.UTF_8.name())).jsonObject
        check(payload.string("jsonrpc") == "2.0")
        return payload
    }

    @Synchronized
    fun send(frame: JsonObject) {
        output.write((frame.toString() + "\n").toByteArray(Charsets.UTF_8))
        output.flush()
    }

    override fun close() = socket.close()

    /**
     * Root 能力变化后向 Core 发送 `helper.capabilities` 能力刷新通知。
     *
     * Core 的 IPC 循环只接受首条 `helper.register` 作为握手，重复注册会被直接丢弃；
     * 能力刷新必须走专用通知，才能在保持同一实例代号的前提下更新工具清单。
     */
    fun refreshToolsIfChanged(accessibilityReady: Boolean? = null) {
        val ready = accessibilityReady ?: registrationReady ?: registeredReady
        val root = AndroidOpsHandlers.rootAvailable(forceRefresh = true)
        if (ready == registeredAccessibilityReady && root == registeredRoot) return
        if (registrationNonce == null) return
        refreshRequestId += 1
        send(rpc(refreshRequestId, "helper.capabilities", buildJsonObject {
            put("accessibility_ready", ready)
            put("methods", AndroidOpsHandlers.supportedRpcMethods())
            put("tools", AndroidOpsHandlers.supportedMcpTools(ready))
        }))
        registeredRoot = root
        registeredAccessibilityReady = ready
    }

    private fun register(nonce: String, ready: Boolean) {
        registrationNonce = nonce
        registrationReady = ready
        registeredReady = ready
        registeredRoot = AndroidOpsHandlers.rootAvailable()
        registeredAccessibilityReady = ready
        val challenge = hex(ByteArray(32).also { SecureRandom().nextBytes(it) })
        send(rpc(1, "helper.register", buildJsonObject {
            put("challenge", challenge)
            put("proof", proof(nonce, "helper", challenge))
            put("android", true)
            put("tasks", true)
            put("mcp", true)
            put("audio", true)
            put("audio_queue", true)
            put("accessibility_ready", ready)
            put("version", BuildConfig.VERSION_NAME)
            put("methods", AndroidOpsHandlers.supportedRpcMethods())
            put("tools", AndroidOpsHandlers.supportedMcpTools(ready))
        }))
        val reply = read()
        val result = reply.obj("result")
        check(reply.number("id") == 1 && result.boolean("ok") &&
            MessageDigest.isEqual(result.string("proof").toByteArray(), proof(nonce, "core", challenge).toByteArray())) {
            "Core IPC 认证失败"
        }
        coreVersion = result.string("core_version")
        online = (result["online"] as? JsonPrimitive)?.booleanOrNull
        idleHeartbeatMillis = (result.number("idle_heartbeat_sec").takeIf { it in 30..60 } ?: 10) * 1_000L
        screenOffHeartbeatMillis = (result.number("screen_off_heartbeat_sec").takeIf { it in 60..120 } ?: 10) * 1_000L
        accessibilityHeartbeat = result.boolean("accessibility_heartbeat")
    }

    private fun readTimeoutMillis(): Int =
        if (idleHeartbeatMillis == 10_000L) 35_000 else (screenOffHeartbeatMillis + 55_000).toInt()

    companion object {
        /** 通知当前进程在下一次心跳后重新声明真实 Root 能力。 */
        fun markToolsDirty() {
            // 清空进程级 Root 缓存；当前连接会在下一次心跳时通过
            // `helper.capabilities` 把新的真实能力清单同步给 Core。
            AndroidOpsHandlers.rootAvailable(forceRefresh = true)
        }
        private fun hex(bytes: ByteArray) = bytes.joinToString("") { "%02x".format(it.toInt() and 255) }

        private fun proof(nonce: String, role: String, challenge: String): String {
            val mac = Mac.getInstance("HmacSHA256")
            mac.init(SecretKeySpec(nonce.toByteArray(Charsets.UTF_8), "HmacSHA256"))
            return hex(mac.doFinal("$role:$challenge".toByteArray(Charsets.UTF_8)))
        }

        fun connect(context: Context, ready: Boolean): CoreIpcClient {
            val storage = context.createDeviceProtectedStorageContext()
            val endpoint = File(storage.dataDir, "ghosthand-ipc.json")
            val raw = endpoint.inputStream().use { input ->
                val bytes = ByteArray(1025)
                var used = 0
                while (used < bytes.size) {
                    val count = input.read(bytes, used, bytes.size - used)
                    if (count < 0) break
                    used += count
                }
                check(used in 1..1024) { "IPC 配置文件大小无效" }
                String(bytes, 0, used, Charsets.UTF_8)
            }
            val config = try {
                Json.parseToJsonElement(raw).jsonObject
            } catch (_: IllegalArgumentException) {
                throw IllegalStateException("IPC 配置文件格式无效")
            }
            val nonce = config.string("nonce")
            check(nonce.length >= 32) { "IPC 配置缺少认证信息" }
            val local = LocalSocket()
            val localFailure: Exception
            try {
                local.connect(LocalSocketAddress("ghosthand-core", LocalSocketAddress.Namespace.ABSTRACT))
                check(local.peerCredentials.uid == 0) { "Unix IPC 对端不是 Root Core" }
                local.soTimeout = 3_000
                return CoreIpcClient(local, local.inputStream, local.outputStream).also {
                    it.register(nonce, ready)
                    local.soTimeout = it.readTimeoutMillis()
                }
            } catch (failure: Exception) {
                localFailure = failure
                runCatching { local.close() }
            }
            val port = config.number("port")
            if (port !in 1..65535) throw IllegalStateException("Unix IPC 连接失败，TCP 备用通道不可用", localFailure)
            val tcp = Socket()
            try {
                tcp.connect(InetSocketAddress("127.0.0.1", port), 2_000)
                tcp.soTimeout = 3_000
                tcp.tcpNoDelay = true
                return CoreIpcClient(tcp, tcp.getInputStream(), tcp.getOutputStream()).also {
                    it.register(nonce, ready)
                    tcp.soTimeout = it.readTimeoutMillis()
                }
            } catch (failure: Exception) {
                runCatching { tcp.close() }
                failure.addSuppressed(localFailure)
                throw failure
            }
        }
    }
}
