package com.ghosthand.agent.overlay

import android.animation.Animator
import android.animation.AnimatorListenerAdapter
import android.animation.ValueAnimator
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.widget.LinearLayout
import android.widget.TextView
import com.ghosthand.agent.ipc.number
import com.ghosthand.agent.ipc.string
import kotlinx.serialization.json.JsonObject

internal class TaskMarqueeOverlay(private val host: OverlayWindowHost) {
    private val context get() = host.context
    private var border: TaskEdgeBorderView? = null
    private var banner: LinearLayout? = null
    private var controls: LinearLayout? = null
    private var dot: TextView? = null
    private var badge: TextView? = null
    private var title: TextView? = null
    private var toggle: TextView? = null
    private var stop: TextView? = null
    private var captureHidden = false
    private var fading: ValueAnimator? = null
    private var opacity = 1f
    val hasWindows get() = banner != null || border != null || controls != null

    fun show(task: JsonObject, onAction: (String) -> Unit) {
        cancelFade()
        opacity = 1f
        try {
            if (banner == null) create()
            val state = task.string("state")
            val paused = state == "paused"
            val cancelling = state == "cancelling"
            val step = task.number("step_index")
            val total = task.number("step_total")
            val heading = when (state) {
                "paused" -> "已暂停"
                "waiting_user" -> "等待确认"
                "cancelling" -> "正在终止"
                else -> "AI 任务"
            }
            badge?.text = when {
                paused || cancelling || state == "waiting_user" -> heading
                step > 0 && total > 0 -> "$step/$total 步"
                step > 0 -> "第 $step 步"
                else -> heading
            }
            title?.apply {
                val name = task.string("step_name").ifBlank { task.string("title") }
                if (text.toString() != name) text = name
                isSelected = !paused
            }
            toggle?.apply {
                text = if (paused) "继续" else "暂停"
                isEnabled = !cancelling
                setOnClickListener { onAction(if (paused) "resume" else "pause") }
            }
            stop?.apply {
                isEnabled = !cancelling
                setOnClickListener { onAction("cancel") }
            }
            border?.setState(state)
            applyVisibility()
        } catch (failure: RuntimeException) {
            host.warn(failure)
            remove()
        }
    }

    private fun create() {
        val edge = TaskEdgeBorderView(context) { color, pulse ->
            dot?.setTextColor(color)
            dot?.alpha = pulse
        }
        border = edge
        host.add(edge, host.layout(-1, -1, false, Gravity.TOP or Gravity.START, fullscreen = true))
        val panel = LinearLayout(context).apply {
            gravity = Gravity.CENTER_VERTICAL
            background = capsule(0xed132237.toInt())
            setPadding(dp(10), 0, dp(9), 0)
            dot = label(15f).apply { text = "●" }
            badge = label(11f).apply {
                background = capsule(0xff26364e.toInt())
                setPadding(dp(6), dp(3), dp(6), dp(3))
                maxWidth = dp(67)
            }
            title = label(13f).apply {
                ellipsize = TextUtils.TruncateAt.MARQUEE
                marqueeRepeatLimit = -1
                setHorizontallyScrolling(true)
            }
            addView(dot, LinearLayout.LayoutParams(dp(19), -2))
            addView(badge, LinearLayout.LayoutParams(-2, -2))
            addView(title, LinearLayout.LayoutParams(0, -2, 1f).apply { marginStart = dp(7) })
        }
        banner = panel
        val width = (context.resources.displayMetrics.widthPixels - dp(132)).coerceAtLeast(dp(96))
        host.add(panel, host.layout(width, dp(44), false, Gravity.TOP or Gravity.START).apply { x = dp(6); y = dp(3) })
        val actions = LinearLayout(context).apply {
            gravity = Gravity.CENTER_VERTICAL
            toggle = label(13f).apply { background = capsule(0xf02c425e.toInt()) }
            stop = label(13f).apply {
                text = "终止"
                background = capsule(0xf0652636.toInt())
            }
            addView(toggle, dp(56), dp(44))
            addView(stop, LinearLayout.LayoutParams(dp(56), dp(44)).apply { marginStart = dp(5) })
        }
        controls = actions
        host.add(actions, host.layout(dp(117), dp(44), true, Gravity.TOP or Gravity.END).apply { x = dp(6); y = dp(3) })
    }

    fun complete(onEnd: () -> Unit) {
        cancelFade()
        if (banner == null) {
            onEnd()
            return
        }
        badge?.text = "已完成"
        title?.isSelected = false
        toggle?.isEnabled = false
        stop?.isEnabled = false
        border?.setState("completed")
        val animation = ValueAnimator.ofFloat(opacity, 0f).apply {
            duration = 600L
            addUpdateListener {
                opacity = it.animatedValue as Float
                applyVisibility()
            }
            addListener(object : AnimatorListenerAdapter() {
                private var cancelled = false

                override fun onAnimationCancel(animation: Animator) {
                    cancelled = true
                }

                override fun onAnimationEnd(animation: Animator) {
                    if (cancelled || fading !== animation) return
                    fading = null
                    remove()
                    onEnd()
                }
            })
        }
        fading = animation
        animation.start()
    }

    fun setCaptureHidden(hidden: Boolean) {
        captureHidden = hidden
        applyVisibility()
    }

    fun remove() {
        cancelFade()
        host.remove(border)
        host.remove(banner)
        host.remove(controls)
        border = null
        banner = null
        controls = null
        dot = null
        badge = null
        title = null
        toggle = null
        stop = null
        opacity = 1f
    }

    private fun cancelFade() {
        val animation = fading
        fading = null
        animation?.cancel()
    }

    private fun applyVisibility() {
        for (window in arrayOf<View?>(border, banner, controls)) {
            window ?: continue
            val visibility = if (captureHidden) View.INVISIBLE else View.VISIBLE
            if (window.visibility != visibility) window.visibility = visibility
            window.alpha = opacity
        }
        if (!captureHidden) border?.invalidate()
    }

    private fun label(size: Float) = TextView(context).apply {
        setTextColor(Color.WHITE)
        setTextSize(size)
        isSingleLine = true
        gravity = Gravity.CENTER
    }

    private fun capsule(color: Int) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = dp(15).toFloat()
        setStroke(dp(1), 0x536d8eb4)
    }

    private fun dp(value: Int): Int = (value * context.resources.displayMetrics.density + 0.5f).toInt()
}

private class TaskEdgeBorderView(
    context: android.content.Context,
    private val updateDot: (Int, Float) -> Unit,
) : EdgeBorderView(context) {
    fun setState(state: String) {
        colors = when (state) {
            "waiting_user" -> 0xfff59e0b.toInt() to 0xffef4444.toInt()
            "cancelling" -> 0xffef4444.toInt() to 0xffef4444.toInt()
            "paused" -> 0xffd5a851.toInt() to 0xff64748b.toInt()
            "completed" -> 0xff34d399.toInt() to 0xff34d399.toInt()
            else -> 0xff38bdf8.toInt() to 0xff8b5cf6.toInt()
        }
        rotationMillis = when (state) {
            "paused", "cancelling", "completed" -> 0
            else -> 2300
        }
        pulseMillis = when (state) {
            "paused", "completed" -> 0
            "cancelling" -> 430
            "waiting_user" -> 820
            else -> 2200
        }
        invalidate()
    }

    override fun onDraw(canvas: android.graphics.Canvas) {
        super.onDraw(canvas)
        val now = android.os.SystemClock.elapsedRealtime()
        val pulse = if (pulseMillis > 0) 0.75 + 0.25 * kotlin.math.sin((now % pulseMillis) * (2 * Math.PI / pulseMillis)) else 1.0
        updateDot(colors.first, pulse.toFloat())
    }
}
