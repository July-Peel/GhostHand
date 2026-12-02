package com.ghosthand.agent.overlay

import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.TextUtils
import android.view.Choreographer
import android.view.Gravity
import android.view.View
import android.view.WindowInsets
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView
import com.ghosthand.agent.ipc.*
import com.ghosthand.agent.service.GhostHandAccessibilityService
import kotlin.coroutines.resume
import kotlinx.coroutines.delay
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonObject

internal class TaskMarqueeOverlay(private val service: GhostHandAccessibilityService) {
    private val windows = requireNotNull(service.getSystemService(WindowManager::class.java))
    private val handler = Handler(Looper.getMainLooper())
    private var title: TextView? = null
    private var controls: LinearLayout? = null
    private var captureHidden = false
    private val restore = Runnable { finishCapture() }

    fun show(task: JsonObject?, onAction: (String) -> Unit) {
        if (task == null || !task.boolean("visible")) {
            remove()
            return
        }
        try {
            val state = task.string("state")
            val paused = state == "paused"
            val cancelling = state == "cancelling"
            val text = if (cancelling) "正在终止…" else task.string("step_name", task.string("title"))
            val step = task.number("step_index")
            if (title == null) {
                val label = TextView(service).apply {
                    setTextColor(Color.WHITE)
                    setTextSize(13f)
                    setPadding(dp(13), 0, dp(143), 0)
                    gravity = Gravity.CENTER_VERTICAL
                    maxLines = 1
                    ellipsize = TextUtils.TruncateAt.END
                }
                windows.addView(label, layout(WindowManager.LayoutParams.MATCH_PARENT, false))
                title = label
                val actions = LinearLayout(service).apply {
                    gravity = Gravity.CENTER
                    addView(button("暂停") { onAction(if (paused) "resume" else "pause") })
                    addView(button("终止") { onAction("cancel") })
                }
                windows.addView(actions, layout(dp(135), true))
                controls = actions
            }
            title?.apply {
                this.text = buildString {
                    append("AI 任务")
                    if (step > 0) append(" · 第 ").append(step).append(" 步")
                    if (paused) append(" · 已暂停")
                    if (text.isNotBlank()) append(" · ").append(text)
                }
                background = GradientDrawable().apply {
                    cornerRadius = dp(18).toFloat()
                    setColor(if (paused) 0xf0754a00.toInt() else 0xe8202429.toInt())
                }
            }
            (controls?.getChildAt(0) as? TextView)?.apply {
                this.text = if (paused) "继续" else "暂停"
                isEnabled = !cancelling
                setOnClickListener { onAction(if (paused) "resume" else "pause") }
            }
            (controls?.getChildAt(1) as? TextView)?.apply {
                isEnabled = !cancelling
                setOnClickListener { onAction("cancel") }
            }
            setHidden(captureHidden)
        } catch (_: WindowManager.BadTokenException) {
            remove()
        } catch (_: SecurityException) {
            remove()
        }
    }

    suspend fun prepareCapture() {
        captureHidden = true
        setHidden(true)
        handler.removeCallbacks(restore)
        handler.postDelayed(restore, 3_000)
        if (title == null && controls == null) return
        val started = SystemClock.uptimeMillis()
        val synchronized = withTimeoutOrNull(120) {
            frame()
            frame()
            delay((40 - (SystemClock.uptimeMillis() - started)).coerceAtLeast(0))
            true
        }
        if (synchronized != true) throw ToolError("E_TIMEOUT")
    }

    fun finishCapture() {
        handler.removeCallbacks(restore)
        captureHidden = false
        setHidden(false)
    }

    fun remove() {
        listOfNotNull(title, controls).forEach { runCatching { windows.removeViewImmediate(it) } }
        title = null
        controls = null
    }

    private fun setHidden(hidden: Boolean) {
        listOfNotNull(title, controls).forEach {
            it.alpha = if (hidden) 0f else 1f
            it.visibility = if (hidden) View.INVISIBLE else View.VISIBLE
        }
    }

    private suspend fun frame() = suspendCancellableCoroutine<Unit> { continuation ->
        val choreographer = Choreographer.getInstance()
        val callback = Choreographer.FrameCallback {
            if (continuation.isActive) continuation.resume(Unit)
        }
        continuation.invokeOnCancellation { choreographer.removeFrameCallback(callback) }
        choreographer.postFrameCallback(callback)
    }

    private fun button(label: String, onClick: () -> Unit) = TextView(service).apply {
        text = label
        setTextColor(Color.WHITE)
        setTextSize(13f)
        gravity = Gravity.CENTER
        minWidth = dp(62)
        minimumHeight = dp(42)
        setOnClickListener { onClick() }
    }

    private fun layout(width: Int, touchable: Boolean): WindowManager.LayoutParams {
        val flags = WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or
            (if (touchable) 0 else WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE)
        return WindowManager.LayoutParams(width, dp(42), WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
            flags, PixelFormat.TRANSLUCENT).apply {
            gravity = Gravity.TOP or (if (touchable) Gravity.END else Gravity.CENTER_HORIZONTAL)
            x = if (touchable) dp(6) else 0
            y = dp(3)
            layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_NEVER
            if (Build.VERSION.SDK_INT >= 30) {
                setFitInsetsTypes(WindowInsets.Type.statusBars() or WindowInsets.Type.displayCutout())
            }
        }
    }

    private fun dp(value: Int): Int = (value * service.resources.displayMetrics.density + 0.5f).toInt()
}
