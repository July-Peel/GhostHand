package com.ghosthand.agent.overlay

import android.content.Context
import android.graphics.Canvas
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.SweepGradient
import android.os.SystemClock
import android.view.View
import kotlin.math.PI
import kotlin.math.sin

internal open class EdgeBorderView(context: Context) : View(context) {
    var rotationMillis = 2400L
    var pulseMillis = 0L
    var colors = 0xff10b981.toInt() to 0xff06b6d4.toInt()
        set(value) {
            if (field == value) return
            field = value
            gradient = null
            invalidate()
        }
    private val density = resources.displayMetrics.density
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }
    private val matrix = Matrix()
    private var gradient: SweepGradient? = null

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        gradient = null
    }

    override fun onDraw(canvas: Canvas) {
        val centerX = width / 2f
        val centerY = height / 2f
        val shader = gradient ?: SweepGradient(centerX, centerY,
            intArrayOf(colors.first, colors.second, colors.first), null).also { gradient = it }
        val now = SystemClock.elapsedRealtime()
        val angle = if (rotationMillis > 0) 360f * (now % rotationMillis) / rotationMillis else 0f
        matrix.setRotate(angle, centerX, centerY)
        shader.setLocalMatrix(matrix)
        paint.shader = shader
        val pulse = if (pulseMillis > 0) 0.68 + 0.32 * sin((now % pulseMillis) * (2 * PI / pulseMillis)) else 0.85
        paint.strokeWidth = 9 * density
        paint.alpha = (60 * pulse).toInt()
        val glowInset = paint.strokeWidth / 2
        canvas.drawRoundRect(glowInset, glowInset, width - glowInset, height - glowInset, 15 * density, 15 * density, paint)
        paint.strokeWidth = 3 * density
        paint.alpha = (255 * pulse).toInt()
        val inset = paint.strokeWidth / 2
        canvas.drawRoundRect(inset, inset, width - inset, height - inset, 15 * density, 15 * density, paint)
        if (isShown && (rotationMillis > 0 || pulseMillis > 0)) postInvalidateOnAnimation()
    }
}
