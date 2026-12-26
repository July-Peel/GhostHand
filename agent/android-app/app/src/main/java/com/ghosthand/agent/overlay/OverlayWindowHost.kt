package com.ghosthand.agent.overlay

import android.content.Context
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.os.Build
import android.provider.Settings
import android.view.Display
import android.view.View
import android.view.WindowInsets
import android.view.WindowManager
import com.ghosthand.agent.RateLimitedLog
import com.ghosthand.agent.ghostHand
import com.ghosthand.agent.service.GhostHandAccessibilityService

internal class OverlayWindowHost(service: Context) {
    private val accessibility = service is GhostHandAccessibilityService
    val context: Context = if (!accessibility && Build.VERSION.SDK_INT >= 30) {
        val display = service.getSystemService(DisplayManager::class.java)?.getDisplay(Display.DEFAULT_DISPLAY)
        display?.let {
            service.createDisplayContext(it).createWindowContext(WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY, null)
        } ?: service
    } else service
    private val windows = requireNotNull(context.getSystemService(WindowManager::class.java))

    fun add(view: View, params: WindowManager.LayoutParams) {
        windows.addView(view, params)
    }

    fun remove(view: View?) {
        if (view == null || view.parent == null) return
        try {
            windows.removeViewImmediate(view)
        } catch (failure: RuntimeException) {
            warn(failure)
        }
    }

    fun layout(width: Int, height: Int, touchable: Boolean, alignment: Int, fullscreen: Boolean = false): WindowManager.LayoutParams {
        val flags = WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or
            WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED or
            (if (touchable) 0 else WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE) or
            (if (fullscreen) WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN else 0)
        val type = if (accessibility) WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY
            else WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
        return WindowManager.LayoutParams(width, height, type, flags, PixelFormat.TRANSLUCENT).apply {
            gravity = alignment
            if (!accessibility && !touchable) {
                // Combined opacity stays below Android's touch-through limit where the border overlaps the banner.
                alpha = if (fullscreen) 0.45f else 0.60f
            }
            if (Build.VERSION.SDK_INT >= 28) {
                layoutInDisplayCutoutMode = if (fullscreen) WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
                    else WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_NEVER
            }
            if (Build.VERSION.SDK_INT >= 30) {
                setFitInsetsTypes(if (fullscreen) 0 else WindowInsets.Type.statusBars() or WindowInsets.Type.displayCutout())
            }
        }
    }

    fun warn(failure: RuntimeException) = log.warn("悬浮窗挂载失败", failure)

    companion object {
        private val log = RateLimitedLog("GhostHandOverlay")

        fun candidates(foreground: Context): List<Context> = listOfNotNull(
            foreground.ghostHand.accessibility.value,
            foreground.takeIf { Settings.canDrawOverlays(it) },
        )

        fun contextFor(foreground: Context): Context? =
            foreground.ghostHand.accessibility.value ?: foreground.takeIf { Settings.canDrawOverlays(it) }
    }
}
