package com.ghosthand.agent.overlay

import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.text.TextUtils
import android.view.Gravity
import android.widget.LinearLayout
import android.widget.TextView
import java.util.Locale
import kotlin.math.sin

internal class MusicMarqueeOverlay(
    private val host: OverlayWindowHost,
    private val control: (String) -> Unit,
) {
    private val context get() = host.context
    private var border: EdgeBorderView? = null
    private var banner: LinearLayout? = null
    private var buttons: LinearLayout? = null
    private var headline: TextView? = null
    private var detail: TextView? = null
    private var badge: TextView? = null
    private var toggle: TextView? = null
    private var secondRow = false
    val hasWindows get() = banner != null || border != null || buttons != null

    fun show(speech: Boolean, state: String, mode: String, title: String, caption: String, status: String,
             position: Long, duration: Long, elapsed: Long, taskVisible: Boolean) {
        if (mode == "silent") { remove(); return }
        val paused = state == "paused"
        try {
            if (taskVisible != secondRow) { secondRow = taskVisible; remove() }
            if (banner == null) create()
            val color = when {
                paused -> 0xfffbbf24.toInt()
                state == "buffering" -> 0xff7dd3fc.toInt()
                speech -> 0xff38bdf8.toInt()
                else -> 0xff34d399.toInt()
            }
            badge?.setTextColor(color)
            badge?.text = "● $status  ${time(position)}" + if (duration > 0) " / ${time(duration)}" else ""
            headline?.apply {
                if (text.toString() != title) text = title
                isSelected = !paused
            }
            detail?.apply {
                if (text.toString() != caption) text = caption
                isSelected = !paused
            }
            toggle?.text = if (paused) "▶ 继续" else "❚❚ 暂停"
            if (!paused && !taskVisible && (mode == "full" || mode == "flash_then_banner" && elapsed < 5000)) {
                if (border == null) {
                    val edge = EdgeBorderView(context)
                    border = edge
                    host.add(edge, host.layout(-1, -1, false, Gravity.TOP or Gravity.START, fullscreen = true))
                }
                border?.let {
                    it.colors = when {
                        state == "buffering" -> (0xff38bdf8.toInt() to 0xff7dd3fc.toInt())
                        speech -> (0xff0ea5e9.toInt() to 0xfff59e0b.toInt())
                        else -> (0xff10b981.toInt() to 0xff06b6d4.toInt())
                    }
                    val pulse = 0.725 + 0.275 * sin(elapsed * 2 * Math.PI / (if (state == "buffering") 900 else 2400))
                    it.alpha = (pulse * if (mode == "full") 1.0 else ((5000 - elapsed) / 500.0).coerceIn(0.0, 1.0)).toFloat()
                    it.invalidate()
                }
            } else {
                host.remove(border)
                border = null
            }
        } catch (failure: RuntimeException) {
            host.warn(failure)
            remove()
        }
    }

    private fun create() {
        val top = if (secondRow) 55 else 6
        val maxWidth = (context.resources.displayMetrics.widthPixels - dp(136)).coerceAtLeast(dp(110))
        val content = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            background = capsule()
            setPadding(dp(12), dp(5), dp(12), dp(5))
            badge = label(12f)
            headline = label(15f, true)
            detail = label(12f, true).apply { setTextColor(0xffc7dae7.toInt()) }
            addView(badge)
            addView(headline)
            addView(detail)
        }
        banner = content
        host.add(content, host.layout(maxWidth, -2, false, Gravity.TOP or Gravity.START).apply { x = dp(6); y = dp(top) })
        val controls = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            background = capsule()
            gravity = Gravity.CENTER
            toggle = label(13f).apply {
                gravity = Gravity.CENTER
                setOnClickListener { control("toggle") }
            }
            val stop = label(13f).apply {
                text = "■ 停止"
                gravity = Gravity.CENTER
                setOnClickListener { control("stop") }
            }
            addView(toggle, dp(61), dp(38))
            addView(stop, dp(55), dp(38))
        }
        buttons = controls
        host.add(controls, host.layout(dp(116), dp(38), true, Gravity.TOP or Gravity.END).apply { x = dp(6); y = dp(top + 6) })
    }

    private fun label(size: Float, scroll: Boolean = false) = TextView(context).apply {
        setTextSize(size)
        setTextColor(Color.WHITE)
        isSingleLine = true
        ellipsize = if (scroll) TextUtils.TruncateAt.MARQUEE else TextUtils.TruncateAt.END
        if (scroll) marqueeRepeatLimit = -1
    }

    private fun capsule() = GradientDrawable().apply {
        setColor(0xed0c1823.toInt())
        cornerRadius = dp(14).toFloat()
    }

    private fun time(ms: Long): String = String.format(Locale.ROOT, "%02d:%02d", ms / 60_000, ms / 1000 % 60)

    fun remove() {
        host.remove(border)
        host.remove(banner)
        host.remove(buttons)
        border = null
        banner = null
        buttons = null
        badge = null
        headline = null
        detail = null
        toggle = null
    }

    private fun dp(value: Int) = (value * context.resources.displayMetrics.density + 0.5f).toInt()
}

