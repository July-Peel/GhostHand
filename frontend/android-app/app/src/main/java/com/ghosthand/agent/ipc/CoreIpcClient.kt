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

    fun read(): JsonObject {
        val frame = ByteArrayOutputStream()
        while (true) {
            val value = reader.read()
            if (value == -1) throw EOFException()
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

    private fun register(nonce: String, ready: Boolean) {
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
        }))
        val reply = read()
        val result = reply.obj("result")
        check(reply.number("id") == 1 && result.boolean("ok") &&
            MessageDigest.isEqual(result.string("proof").toByteArray(), proof(nonce, "core", challenge).toByteArray()))
    }

    companion object {
        private fun hex(bytes: ByteArray) = bytes.joinToString("") { "%02x".format(it.toInt() and 255) }

        private fun proof(nonce: String, role: String, challenge: String): String {
            val mac = Mac.getInstance("HmacSHA256")
            mac.init(SecretKeySpec(nonce.toByteArray(Charsets.UTF_8), "HmacSHA256"))
            return hex(mac.doFinal("$role:$challenge".toByteArray(Charsets.UTF_8)))
        }

        fun connect(context: Context, ready: Boolean): CoreIpcClient {
            val storage = context.createDeviceProtectedStorageContext()
            val endpoint = File(storage.dataDir, "ghosthand-ipc.json")
            check(endpoint.length() in 1L..1024L)
            val config = Json.parseToJsonElement(endpoint.readText()).jsonObject
            val nonce = config.string("nonce")
            check(nonce.length >= 32)
            val local = LocalSocket()
            try {
                local.connect(LocalSocketAddress("ghosthand-core", LocalSocketAddress.Namespace.ABSTRACT))
                check(local.peerCredentials.uid == 0)
                local.soTimeout = 35_000
                return CoreIpcClient(local, local.inputStream, local.outputStream).also { it.register(nonce, ready) }
            } catch (_: Exception) {
                runCatching { local.close() }
            }
            val port = config.number("port")
            check(port in 1..65535)
            val tcp = Socket()
            try {
                tcp.connect(InetSocketAddress("127.0.0.1", port), 2_000)
                tcp.soTimeout = 35_000
                tcp.tcpNoDelay = true
                return CoreIpcClient(tcp, tcp.getInputStream(), tcp.getOutputStream()).also { it.register(nonce, ready) }
            } catch (failure: Exception) {
                runCatching { tcp.close() }
                throw failure
            }
        }
    }
}
