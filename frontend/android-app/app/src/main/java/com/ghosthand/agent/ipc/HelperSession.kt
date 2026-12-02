package com.ghosthand.agent.ipc

import android.app.KeyguardManager
import android.content.Context
import android.os.PowerManager
import com.ghosthand.agent.ghostHand
import java.io.Closeable
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.collect
import kotlinx.serialization.json.*

internal class HelperSession(
    private val context: Context,
    private val updateNotification: (JsonObject?) -> Unit,
) : Closeable {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val calls = mutableMapOf<Int, Pending>()
    private var currentTask: JsonObject? = null
    private var closed = false
    private val heartbeatID = java.util.concurrent.atomic.AtomicInteger(100)
    @Volatile private var client: CoreIpcClient? = null
    private data class Pending(val task: String, val job: Job)

    init {
        scope.launch {
            var previous = context.ghostHand.accessibility.value
            context.ghostHand.accessibility.collect { active ->
                if (previous !== active) {
                    previous?.overlay?.remove()
                    previous = active
                    client?.closeSafely()
                }
            }
        }
        scope.launch(Dispatchers.IO) { maintainConnection() }
    }

    private suspend fun maintainConnection() {
        while (currentCoroutineContext().isActive) {
            try {
                val access = context.ghostHand.accessibility.value
                val connection = CoreIpcClient.connect(context, access != null)
                client = connection
                connection.use {
                    if (context.ghostHand.accessibility.value !== access) return@use
                    context.ghostHand.connected.value = true
                    coroutineScope {
                        val heartbeat = launch {
                            while (isActive) {
                                try {
                                    sendHeartbeat(connection)
                                } catch (failure: Exception) {
                                    connection.closeSafely()
                                    throw failure
                                }
                                delay(10_000)
                            }
                        }
                        try {
                            while (isActive) {
                                val frame = connection.read()
                                withContext(Dispatchers.Main.immediate) { receive(connection, frame) }
                            }
                        } finally {
                            heartbeat.cancel()
                        }
                    }
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                // Core and the APK can be provisioned or restarted independently.
            } finally {
                client = null
                context.ghostHand.connected.value = false
                withContext(NonCancellable + Dispatchers.Main.immediate) {
                    calls.values.forEach { it.job.cancel() }
                    calls.clear()
                    showTask(null)
                    context.ghostHand.accessibility.value?.overlay?.finishCapture()
                }
            }
            delay(1_000)
        }
    }

    fun reportScreenChange() {
        val connection = client ?: return
        scope.launch(Dispatchers.IO) {
            runCatching { sendHeartbeat(connection) }.onFailure { connection.closeSafely() }
        }
    }

    private fun sendHeartbeat(connection: CoreIpcClient) {
        val screen = when {
            !requireNotNull(context.getSystemService(PowerManager::class.java)).isInteractive -> "screen_off"
            requireNotNull(context.getSystemService(KeyguardManager::class.java)).isKeyguardLocked -> "locked"
            else -> "unlocked"
        }
        connection.send(rpc(heartbeatID.incrementAndGet(), "helper.heartbeat", buildJsonObject {
            put("desktop_state", screen)
        }))
    }

    private fun receive(connection: CoreIpcClient, frame: JsonObject) {
        val id = frame.number("id")
        val params = frame.obj("params")
        when (val method = frame.string("method")) {
            "" -> return // Heartbeat acknowledgment.
            "task.overlay" -> {
                if (params.boolean("visible")) showTask(params)
                else if (currentTask?.string("task_id") == params.string("task_id")) showTask(null)
            }
            "screen.cancel" -> cancelCalls(params.string("task_id"))
            "overlay.finish_capture" -> context.ghostHand.accessibility.value?.overlay?.finishCapture()
            "overlay.prepare_capture", "mcp.call" -> {
                if (id <= 0) return
                val task = params.string("task_id")
                val job = scope.launch(start = CoroutineStart.LAZY) {
                    var response: JsonObject
                    try {
                        val service = context.ghostHand.accessibility.value
                        val data = when (method) {
                            "mcp.call" -> service?.tools?.execute(params) ?: throw ToolError("E_HELPER_UNAVAILABLE")
                            else -> {
                                service?.overlay?.prepareCapture()
                                buildJsonObject { put("ok", true) }
                            }
                        }
                        response = buildJsonObject { put("data", data) }
                    } catch (_: CancellationException) {
                        response = error("E_CANCELLED")
                    } catch (failure: ToolError) {
                        response = error(failure.message.orEmpty())
                    } catch (_: Exception) {
                        response = error("Android 执行器操作失败")
                    } finally {
                        calls.remove(id)
                    }
                    withContext(NonCancellable + Dispatchers.IO) {
                        if (client === connection) {
                            runCatching { connection.send(rpc(id, result = response)) }
                                .onFailure { connection.closeSafely() }
                        }
                    }
                }
                calls.put(id, Pending(task, job))?.job?.cancel()
                job.start()
            }
        }
    }

    private fun error(message: String) = buildJsonObject { put("error", message.take(1024)) }

    private fun cancelCalls(task: String) {
        calls.values.filter { it.task == task }.forEach { it.job.cancel() }
    }

    private fun showTask(task: JsonObject?) {
        currentTask = task
        if (!closed) updateNotification(task)
        context.ghostHand.accessibility.value?.overlay?.show(task, ::control)
    }

    fun control(action: String) {
        val task = currentTask ?: return
        val taskId = task.string("task_id")
        val connection = client ?: return
        val next = when (action) {
            "pause" -> "paused"
            "resume" -> "running"
            "cancel" -> "cancelling"
            else -> return
        }
        if (task.string("state") == "cancelling") return
        showTask(JsonObject(task.toMutableMap().apply { put("state", JsonPrimitive(next)) }))
        scope.launch(Dispatchers.IO) {
            val sent = runCatching {
                connection.send(rpc(method = "task.control", params = buildJsonObject {
                    put("task_id", taskId)
                    put("action", action)
                }))
            }
            if (sent.isFailure) connection.closeSafely()
        }
        if (action != "resume") cancelCalls(taskId)
    }

    private fun CoreIpcClient.closeSafely() { runCatching { close() } }

    override fun close() {
        closed = true
        scope.cancel()
        client?.closeSafely()
    }
}
