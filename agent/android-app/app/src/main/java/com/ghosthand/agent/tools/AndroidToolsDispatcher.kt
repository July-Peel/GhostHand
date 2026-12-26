package com.ghosthand.agent.tools

import android.accessibilityservice.AccessibilityService
import android.app.KeyguardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.os.Build
import android.os.PowerManager
import android.util.Base64
import android.view.Display
import com.ghosthand.agent.ghostHand
import com.ghosthand.agent.ipc.*
import com.ghosthand.agent.service.GhostHandAccessibilityService
import com.topjohnwu.superuser.Shell
import java.io.ByteArrayOutputStream
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.*

internal class AndroidToolsDispatcher(private val context: Context) {
    val inspector = UiInspector(context)
    private val gesture = GestureExecutor(context, inspector)
    private val clipboard = ClipboardTool(context)
    private val textInput = TextInputExecutor(context, inspector, clipboard)
    private val waiter = UiWaiter(inspector, context.ghostHand.windowEvents)
    private val launcher = AppLauncher(context)

    private fun ensureUnlocked() {
        if (!requireNotNull(context.getSystemService(PowerManager::class.java)).isInteractive ||
            requireNotNull(context.getSystemService(KeyguardManager::class.java)).isKeyguardLocked) {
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

    /** 截屏优先走 Root `screencap -p`（不依赖无障碍，不受冷却和 FLAG_SECURE 限制），无 Root 或失败时再回退无障碍 `takeScreenshot`。 */
    private suspend fun observeScreen(): JsonObject {
        if (AndroidOpsHandlers.rootAvailable()) {
            val rootFrame = runCatching { observeScreenViaRoot() }.getOrNull()
            if (rootFrame != null) return rootFrame
        }
        val service = context.ghostHand.accessibility.value
            ?: throw ToolError(
                if (AndroidOpsHandlers.rootAvailable()) "E_SCREEN_CAPTURE_FAILED" else "E_HELPER_UNAVAILABLE",
            )
        return observeScreenViaAccessibility(service)
    }

    private suspend fun observeScreenViaRoot(): JsonObject? = withContext(Dispatchers.IO) {
        val res = Shell.cmd("screencap -p | base64").exec()
        if (!res.isSuccess) return@withContext null
        val encoded = res.out.joinToString("")
        if (encoded.isEmpty()) return@withContext null
        val pngBytes = runCatching { Base64.decode(encoded, Base64.DEFAULT) }.getOrNull()
            ?.takeIf { it.isNotEmpty() } ?: return@withContext null
        val bitmap = BitmapFactory.decodeByteArray(pngBytes, 0, pngBytes.size)
            ?: return@withContext null
        encodeScreenshot(bitmap)
    }

    private suspend fun observeScreenViaAccessibility(service: GhostHandAccessibilityService): JsonObject {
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
            val res = withContext(Dispatchers.IO) {
                AndroidOpsHandlers.handleDevicePower(context, mapped, args)
            }
            if (!res.ok) throw ToolError(res.code)
            return res.toJsonObject()
        }
        if (toolName == "device.get_status") return withContext(Dispatchers.IO) {
            AndroidOpsHandlers.deviceStatus(context, args)
        }
        if (toolName in setOf("fs.list", "fs.read", "fs.write")) {
            if (!call.boolean("approved") && toolName == "fs.write") throw ToolError("E_APPROVAL_REQUIRED")
            return AndroidOpsHandlers.handleFileTool(context, toolName, args)
        }
        if (toolName == "shell.exec" || toolName == "script.run") {
            if (!call.boolean("approved")) throw ToolError("E_APPROVAL_REQUIRED")
            return AndroidOpsHandlers.handleCommandTool(toolName, args)
        }
        if (toolName == "process.list") return AndroidOpsHandlers.handleProcessList(context, args)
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
