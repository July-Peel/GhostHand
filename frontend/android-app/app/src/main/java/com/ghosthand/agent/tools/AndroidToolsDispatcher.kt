package com.ghosthand.agent.tools

import android.accessibilityservice.AccessibilityService
import android.app.KeyguardManager
import android.graphics.Bitmap
import android.os.Build
import android.os.PowerManager
import android.util.Base64
import android.view.Display
import com.ghosthand.agent.ipc.*
import com.ghosthand.agent.service.GhostHandAccessibilityService
import java.io.ByteArrayOutputStream
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.serialization.json.*

internal class AndroidToolsDispatcher(private val service: GhostHandAccessibilityService) {
    val inspector = UiInspector(service)
    private val gesture = GestureExecutor(service, inspector)
    private val clipboard = ClipboardTool(service)
    private val textInput = TextInputExecutor(inspector, clipboard)
    private val waiter = UiWaiter(inspector, service.windowEvents)
    private val launcher = AppLauncher(service)

    private fun ensureUnlocked() {
        if (!requireNotNull(service.getSystemService(PowerManager::class.java)).isInteractive ||
            requireNotNull(service.getSystemService(KeyguardManager::class.java)).isKeyguardLocked) {
            throw ToolError("E_DESKTOP_LOCKED")
        }
    }

    // Leave room for base64 expansion and the JSON envelope in the 320 KiB IPC frame.
    private fun encodeScreenshot(original: Bitmap): JsonObject {
        val width = original.width
        val height = original.height
        var image = original
        try {
            val stream = ByteArrayOutputStream()
            for (quality in listOf(78, 60, 50, 45, 40, 35, 30)) {
                if (quality <= 50) {
                    val scaled = Bitmap.createScaledBitmap(
                        image, (image.width * 3 / 4).coerceAtLeast(1),
                        (image.height * 3 / 4).coerceAtLeast(1), true,
                    )
                    if (scaled !== image) image.recycle()
                    image = scaled
                }
                stream.reset()
                if (!image.compress(Bitmap.CompressFormat.JPEG, quality, stream)) break
                if (stream.size() > 225 * 1024) continue
                return buildJsonObject {
                    put("mime_type", "image/jpeg")
                    put("size_bytes", stream.size())
                    put("width", image.width)
                    put("height", image.height)
                    put("screen_width", width)
                    put("screen_height", height)
                    put("image_base64", Base64.encodeToString(stream.toByteArray(), Base64.NO_WRAP))
                }
            }
            throw ToolError("E_SCREEN_CAPTURE_FAILED")
        } finally {
            image.recycle()
        }
    }

    /** 通过 Android API 30+ AccessibilityService.takeScreenshot 截取受限大小 JPEG 画面供视觉观察。 */
    private suspend fun observeScreen(): JsonObject {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            throw ToolError("E_CAP_UNSUPPORTED")
        }
        return suspendCancellableCoroutine { cont ->
            service.takeScreenshot(
                Display.DEFAULT_DISPLAY,
                service.mainExecutor,
                object : AccessibilityService.TakeScreenshotCallback {
                    override fun onSuccess(result: AccessibilityService.ScreenshotResult) {
                        try {
                            val hw = result.hardwareBuffer.use { buffer ->
                                if (!cont.isActive) return
                                Bitmap.wrapHardwareBuffer(buffer, result.colorSpace)
                            } ?: throw ToolError("E_SCREEN_CAPTURE_FAILED")
                            val soft = try {
                                hw.copy(Bitmap.Config.ARGB_8888, false)
                            } finally {
                                hw.recycle()
                            } ?: throw ToolError("E_SCREEN_CAPTURE_FAILED")
                            val encoded = encodeScreenshot(soft)
                            if (cont.isActive) cont.resume(encoded)
                        } catch (err: ToolError) {
                            if (cont.isActive) cont.resumeWithException(err)
                        } catch (_: Exception) {
                            if (cont.isActive) cont.resumeWithException(ToolError("E_SCREEN_CAPTURE_FAILED"))
                        }
                    }

                    override fun onFailure(errorCode: Int) {
                        if (cont.isActive) {
                            cont.resumeWithException(ToolError("E_SCREEN_CAPTURE_FAILED:$errorCode"))
                        }
                    }
                },
            )
        }
    }

    suspend fun execute(call: JsonObject): JsonObject {
        val toolName = call.string("tool_name")
        val args = call.obj("arguments")
        if (toolName == "device.power_screen") {
            val action = args.string("action")
            val mapped = when (action) {
                "wake" -> "device.wake"
                // Go corePowerScreen：lock_workstation 与 screen_off 同样触发系统锁屏/熄屏。
                "screen_off", "lock_workstation" -> "device.screen_off"
                "keep_awake" -> "device.keep_awake"
                else -> throw ToolError("E_TOOL_ARGUMENTS")
            }
            val res = AndroidOpsHandlers.handleDevicePower(service, mapped, args)
            if (!res.ok) throw ToolError(res.code)
            return res.toJsonObject()
        }
        if (toolName == "device.get_status") return kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) {
            AndroidOpsHandlers.deviceStatus(service, args)
        }
        if (toolName in setOf("fs.list", "fs.read", "fs.write")) {
            if (!call.boolean("approved") && toolName == "fs.write") throw ToolError("E_APPROVAL_REQUIRED")
            return AndroidOpsHandlers.handleFileTool(service, toolName, args)
        }
        if (toolName == "shell.exec" || toolName == "script.run") {
            if (!call.boolean("approved")) throw ToolError("E_APPROVAL_REQUIRED")
            return AndroidOpsHandlers.handleCommandTool(toolName, args)
        }
        if (toolName == "process.list") return AndroidOpsHandlers.handleProcessList(service, args)
        if (toolName == "process.manage") {
            if (!call.boolean("approved")) throw ToolError("E_APPROVAL_REQUIRED")
            return AndroidOpsHandlers.handleCommandTool(toolName, args)
        }
        ensureUnlocked()
        val window = call.string("window_id")
        return when (toolName) {
            "ui.inspect" -> inspector.inspect(args)
            "screen.observe" -> {
                if (args.boolean("window_only") || args.boolean("annotate") ||
                    args.string("window_id").isNotBlank() || args.number("monitor", 0) != 0
                ) throw ToolError("E_CAP_UNSUPPORTED")
                observeScreen()
            }
            "ui.click" -> gesture.click(args, window, call.boolean("approved"))
            "ui.input_text" -> textInput.input(args, window)
            "ui.scroll_swipe" -> gesture.scroll(args, window)
            "ui.press_key" -> gesture.press(args)
            "ui.wait_for" -> waiter.waitFor(args, ::ensureUnlocked)
            "app.launch" -> launcher.launch(args)
            "clipboard.manage" -> clipboard.manage(args)
            else -> throw ToolError("E_CAP_UNSUPPORTED")
        }
    }
}
