package com.ghosthand.agent.ipc

import android.app.KeyguardManager
import android.content.Context
import android.os.PowerManager
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Choreographer
import com.ghosthand.agent.RateLimitedLog
import com.ghosthand.agent.ghostHand
import com.ghosthand.agent.overlay.OverlayWindowHost
import com.ghosthand.agent.overlay.OverlayPermission
import com.ghosthand.agent.overlay.TaskMarqueeOverlay
import com.ghosthand.agent.tools.AndroidToolsDispatcher
import com.ghosthand.agent.tools.MusicPlayerTool
import com.ghosthand.agent.tools.MediaBadge
import java.io.Closeable
import kotlin.coroutines.resume
import kotlinx.coroutines.*
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.collect
import kotlinx.serialization.json.*

internal class HelperSession(
    private val context: Context,
    private val updateNotification: (JsonObject?) -> Unit,
    updateMedia: (MediaBadge?) -> Unit,
) : Closeable {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val calls = mutableMapOf<Int, Pending>()
    private var currentTask: JsonObject? = null
    @Volatile private var taskActive = false
    private var overlayContext: Context? = null
    private var taskOverlay: TaskMarqueeOverlay? = null
    private var captureHidden = false
    private val captureHandler = Handler(Looper.getMainLooper())
    private val restoreCapture = Runnable { finishCapture() }
    private val log = RateLimitedLog("GhostHandIPC")
    private var closed = false
    private val heartbeatID = java.util.concurrent.atomic.AtomicInteger(100)
    @Volatile private var client: CoreIpcClient? = null
    private val tools = AndroidToolsDispatcher(context)
    private val audioEvents = Channel<Pair<CoreIpcClient, JsonObject>>(64)
    private val audio = MusicPlayerTool(context, scope, ::audioEvent, updateMedia)
    private data class Pending(val task: String, val job: Job)

    init {
        scope.launch {
            var previous = context.ghostHand.accessibility.value
            context.ghostHand.accessibility.collect { active ->
                if (previous !== active) {
                    refreshTaskOverlay()
                    audio.refreshOverlay()
                    previous = active
                    client?.let { connection ->
                        if (connection.accessibilityHeartbeat) {
                            scope.launch(Dispatchers.IO) {
                                runCatching { sendHeartbeat(connection) }.onFailure { connectionFailed(connection, it) }
                            }
                        } else connection.closeSafely()
                    }
                }
            }
        }
        scope.launch(Dispatchers.IO) {
            for ((connection, frame) in audioEvents) {
                if (client !== connection) continue
                runCatching { connection.send(rpc(method = "audio.state_changed", params = frame)) }
                    .onFailure { connectionFailed(connection, it) }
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
                    if (!connection.accessibilityHeartbeat && context.ghostHand.accessibility.value !== access) return@use
                    context.ghostHand.lastIpcIssue.value = null
                    context.ghostHand.coreVersion.value = connection.coreVersion
                    context.ghostHand.coreOnline.value = connection.online
                    context.ghostHand.connected.value = true
                    coroutineScope {
                        val heartbeat = launch {
                            while (isActive) {
                                val screen = try {
                                    sendHeartbeat(connection)
                                } catch (failure: Exception) {
                                    connection.closeSafely()
                                    throw failure
                                }
                                delay(when {
                                    taskActive -> 10_000L
                                    screen == "screen_off" -> connection.screenOffHeartbeatMillis
                                    else -> connection.idleHeartbeatMillis
                                })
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
            } catch (failure: Exception) {
                recordIpcIssue(failure)
            } finally {
                client = null
                context.ghostHand.connected.value = false
                context.ghostHand.coreVersion.value = ""
                context.ghostHand.coreOnline.value = null
                withContext(NonCancellable + Dispatchers.Main.immediate) {
                    calls.values.forEach { it.job.cancel() }
                    calls.clear()
                    if (!closed) {
                        showTask(null)
                        finishCapture()
                        audio.disconnect()
                    }
                }
            }
            delay(1_000)
        }
    }

    fun reportScreenChange() {
        refreshTaskOverlay()
        audio.refreshOverlay()
        val connection = client ?: return
        scope.launch(Dispatchers.IO) {
            runCatching { sendHeartbeat(connection) }.onFailure { connectionFailed(connection, it) }
        }
    }

    fun windowConfigurationChanged() {
        taskOverlay?.remove()
        taskOverlay = null
        overlayContext = null
        if (currentTask == null) audio.taskVisible(false)
        refreshTaskOverlay()
        audio.windowConfigurationChanged()
    }

    private fun sendHeartbeat(connection: CoreIpcClient): String {
        val screen = when {
            !requireNotNull(context.getSystemService(PowerManager::class.java)).isInteractive -> "screen_off"
            requireNotNull(context.getSystemService(KeyguardManager::class.java)).isKeyguardLocked -> "locked"
            else -> "unlocked"
        }
        val accessibilityReady = context.ghostHand.accessibility.value != null
        connection.refreshToolsIfChanged(accessibilityReady)
        connection.send(rpc(heartbeatID.incrementAndGet(), "helper.heartbeat", buildJsonObject {
            put("desktop_state", screen)
            if (connection.accessibilityHeartbeat) {
                put("accessibility_ready", accessibilityReady)
            }
        }))
        return screen
    }

    private fun receive(connection: CoreIpcClient, frame: JsonObject) {
        val id = frame.number("id")
        val params = frame.obj("params")
        when (val method = frame.string("method")) {
            "" -> return // Heartbeat acknowledgment.
            "core.status" -> context.ghostHand.coreOnline.value = params.boolean("online")
            "task.overlay" -> {
                if (params.boolean("visible")) showTask(params)
                else if (currentTask?.string("task_id") == params.string("task_id")) {
                    showTask(null, params.string("state") == "succeeded")
                }
            }
            "screen.cancel" -> cancelCalls(params.string("task_id"))
            "overlay.finish_capture" -> finishCapture()
            "helper.restart", "apk.update", "device.reboot", "device.wake", "device.keep_awake", "device.screen_off",
            "rdp.preflight", "rdp.unlock", "rdp.lock" -> {
                if (id <= 0) return
                scope.launch(Dispatchers.IO) {
                    val outcome = when (method) {
                        "helper.restart" -> AndroidOpsHandlers.handleHelperRestart(params) {
                            scope.launch(Dispatchers.IO) {
                                delay(200)
                                connection.closeSafely()
                            }
                        }
                        "apk.update" -> AndroidOpsHandlers.handleApkUpdate(context, params)
                        "device.reboot", "device.wake", "device.keep_awake", "device.screen_off" ->
                            AndroidOpsHandlers.handleDevicePower(context, method, params)
                        else -> AndroidOpsHandlers.handleUnsupportedRdp(method)
                    }
                    if (client === connection) {
                        runCatching { connection.send(rpc(id, result = outcome.toJsonObject())) }
                            .onFailure { connectionFailed(connection, it) }
                    }
                }
            }
            "overlay.prepare_capture", "mcp.call", "audio.play", "audio.enqueue", "audio.dequeue", "audio.control", "audio.overlay", "audio.clipboard", "audio.folder", "audio.scan" -> {
                if (id <= 0) return
                val task = params.string("task_id")
                val job = scope.launch(start = CoroutineStart.LAZY) {
                    var response: JsonObject
                    try {
                        val data = when (method) {
                            "mcp.call" -> if (params.string("tool_name") == "device.get_status") {
                                withContext(Dispatchers.IO) {
                                    AndroidOpsHandlers.deviceStatus(context, params.obj("arguments"))
                                }
                            } else if (params.string("tool_name") == "device.power_screen") {
                                val args = params.obj("arguments")
                                val operation = when (args.string("action")) {
                                    "wake" -> "device.wake"
                                    "keep_awake" -> "device.keep_awake"
                                    "screen_off", "lock_workstation" -> "device.screen_off"
                                    else -> throw ToolError("E_TOOL_ARGUMENTS")
                                }
                                val outcome = withContext(Dispatchers.IO) {
                                    AndroidOpsHandlers.handleDevicePower(context, operation, args)
                                }
                                if (!outcome.ok) throw ToolError(outcome.code)
                                outcome.toJsonObject()
                            } else if (params.string("tool_name") == "screen.observe" && !captureHidden) {
                                try {
                                    prepareCapture()
                                    tools.execute(params)
                                } finally {
                                    finishCapture()
                                }
                            } else {
                                tools.execute(params)
                            }
                            "overlay.prepare_capture" -> {
                                prepareCapture()
                                buildJsonObject { put("ok", true) }
                            }
                            else -> audio.execute(method, params)
                        }
                        response = buildJsonObject { put("data", data) }
                    } catch (_: CancellationException) {
                        response = error("E_CANCELLED")
                    } catch (failure: ToolError) {
                        log.warn("Android 工具执行失败：$method/${params.string("tool_name")} -> ${failure.message}", failure)
                        response = error(failure.message.orEmpty())
                    } catch (failure: IllegalArgumentException) {
                        response = error(failure.message?.takeIf { it.isNotBlank() } ?: "E_TOOL_ARGUMENTS")
                    } catch (failure: IllegalStateException) {
                        response = error(failure.message?.takeIf { it.isNotBlank() } ?: "E_CAP_UNSUPPORTED")
                    } catch (_: SecurityException) {
                        response = error("E_PATH_ESCAPE")
                    } catch (failure: Exception) {
                        log.warn("Android 执行器操作失败：$method", failure)
                        response = error("Android 执行器操作失败")
                    } finally {
                        calls.remove(id)
                    }
                    withContext(NonCancellable + Dispatchers.IO) {
                        if (client === connection) {
                            runCatching { connection.send(rpc(id, result = response)) }
                                .onFailure { connectionFailed(connection, it) }
                        }
                    }
                }
                calls.put(id, Pending(task, job))?.job?.cancel()
                job.start()
            }
            else -> {
                // 对所有未知 IPC 方法返回结构化 method_not_supported，绝不中断连接（Doc 08 §5）。
                if (id > 0) {
                    val unsupported = AndroidOpsOutcome(
                        ok = false,
                        code = "method_not_supported",
                        stage = "unsupported",
                        message = "Android Helper 不支持方法：$method",
                    ).toJsonObject()
                    scope.launch(Dispatchers.IO) {
                        if (client === connection) {
                            runCatching { connection.send(rpc(id, result = unsupported)) }
                                .onFailure { connectionFailed(connection, it) }
                        }
                    }
                }
            }
        }
    }

    private fun error(message: String) = buildJsonObject { put("error", message.take(1024)) }

    private fun cancelCalls(task: String) {
        calls.values.filter { it.task == task }.forEach { it.job.cancel() }
    }

    private fun screenInteractive() =
        requireNotNull(context.getSystemService(PowerManager::class.java)).isInteractive

    private fun refreshTaskOverlay() {
        // Keep task state and notification controls. ACTION_SCREEN_ON restores the
        // latest step, without allocating full-screen surfaces while asleep.
        if (!screenInteractive()) {
            if (taskOverlay != null) {
                taskOverlay?.remove()
                taskOverlay = null
                overlayContext = null
                if (currentTask == null) audio.taskVisible(false)
            }
            return
        }
        val task = currentTask ?: return
        for (target in OverlayWindowHost.candidates(context)) {
            if (target !== overlayContext) {
                taskOverlay?.remove()
                taskOverlay = null
                overlayContext = null
            }
            try {
                val overlay = taskOverlay ?: TaskMarqueeOverlay(OverlayWindowHost(target))
                overlayContext = target
                taskOverlay = overlay
                overlay.setCaptureHidden(captureHidden)
                overlay.show(task, ::control)
                if (overlay.hasWindows) return
            } catch (failure: RuntimeException) {
                log.warn("任务悬浮窗初始化失败", failure)
            }
        }
        taskOverlay?.remove()
        taskOverlay = null
        overlayContext = null
    }

    private fun showTask(task: JsonObject?, completed: Boolean = false) {
        val newTask = task != null && currentTask?.string("task_id") != task.string("task_id")
        currentTask = task
        context.ghostHand.taskActive.value = task != null
        taskActive = when (task?.string("state")) {
            "running", "cancelling" -> true
            else -> false
        }
        if (!closed) updateNotification(task)
        if (task != null) {
            audio.taskVisible(true)
            refreshTaskOverlay()
            if (newTask && taskOverlay == null && screenInteractive()) {
                scope.launch {
                    if (OverlayPermission.ensure(context) && !closed) refreshTaskOverlay()
                }
            }
        } else if (completed && taskOverlay != null) {
            taskOverlay?.complete {
                if (currentTask == null) {
                    taskOverlay = null
                    overlayContext = null
                    audio.taskVisible(false)
                }
            }
        } else {
            taskOverlay?.remove()
            taskOverlay = null
            overlayContext = null
            audio.taskVisible(false)
        }
    }

    private suspend fun prepareCapture() {
        captureHidden = true
        val taskHadWindows = taskOverlay?.hasWindows == true
        taskOverlay?.setCaptureHidden(true)
        val audioHadWindows = audio.setCaptureHidden(true)
        captureHandler.removeCallbacks(restoreCapture)
        captureHandler.postDelayed(restoreCapture, 5_000)
        if (!taskHadWindows && !audioHadWindows) return
        val started = SystemClock.uptimeMillis()
        val hidden = withTimeoutOrNull(180) {
            nextFrame()
            nextFrame()
            delay((40 - (SystemClock.uptimeMillis() - started)).coerceAtLeast(0))
            true
        }
        if (hidden != true) throw ToolError("E_TIMEOUT")
    }

    private fun finishCapture() {
        captureHandler.removeCallbacks(restoreCapture)
        captureHidden = false
        taskOverlay?.setCaptureHidden(false)
        audio.setCaptureHidden(false)
    }

    private suspend fun nextFrame() = suspendCancellableCoroutine<Unit> { continuation ->
        val choreographer = Choreographer.getInstance()
        val callback = Choreographer.FrameCallback {
            if (continuation.isActive) continuation.resume(Unit)
        }
        continuation.invokeOnCancellation { choreographer.removeFrameCallback(callback) }
        choreographer.postFrameCallback(callback)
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
            sent.onFailure { connectionFailed(connection, it) }
        }
        if (action != "resume") cancelCalls(taskId)
    }

    private fun audioEvent(event: JsonObject) {
        val connection = client ?: return
        if (audioEvents.trySend(connection to event).isFailure) {
            connectionFailed(connection, IllegalStateException("IPC 音频事件队列已满"))
        }
    }

    fun audioControl(action: String) = audio.local(action)

    private fun CoreIpcClient.closeSafely() { runCatching { close() } }

    private fun connectionFailed(connection: CoreIpcClient, failure: Throwable) {
        if (client === connection) recordIpcIssue(failure)
        connection.closeSafely()
    }

    private fun recordIpcIssue(failure: Throwable) {
        val reason = failure.message?.take(240) ?: failure.javaClass.simpleName
        context.ghostHand.lastIpcIssue.value = reason
        log.warn("Android IPC 连接中断：$reason", failure)
    }

    override fun close() {
        closed = true
        context.ghostHand.taskActive.value = false
        captureHandler.removeCallbacks(restoreCapture)
        taskOverlay?.remove()
        tools.inspector.clear()
        scope.cancel()
        audio.close()
        client?.closeSafely()
    }
}
