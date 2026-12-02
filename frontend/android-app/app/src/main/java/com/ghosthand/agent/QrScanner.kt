package com.ghosthand.agent

import android.view.ViewGroup
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import com.google.zxing.BinaryBitmap
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

@Composable
internal fun QrScanner(activity: MainActivity, modifier: Modifier, onScan: (String) -> Unit, onError: (String) -> Unit) {
    val preview = remember(activity) {
        PreviewView(activity).apply {
            layoutParams = ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
        }
    }
    AndroidView(factory = { preview }, modifier = modifier)
    DisposableEffect(activity, preview) {
        val executor = Executors.newSingleThreadExecutor()
        val main = ContextCompat.getMainExecutor(activity)
        val closed = AtomicBoolean(false)
        val found = AtomicBoolean(false)
        val provider = ProcessCameraProvider.getInstance(activity)
        val cameraPreview = Preview.Builder().build()
        val analysis = ImageAnalysis.Builder().setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST).build()
        cameraPreview.setSurfaceProvider(preview.surfaceProvider)
        analysis.setAnalyzer(executor) { frame ->
            val value = try {
                if (found.get() || closed.get()) null else readQr(frame)
            } finally { frame.close() }
            if (value != null && found.compareAndSet(false, true)) main.execute {
                if (!closed.get()) onScan(value)
            }
        }
        provider.addListener({
            if (!closed.get()) {
                runCatching {
                    val camera = provider.get()
                    val selector = if (camera.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA)) CameraSelector.DEFAULT_BACK_CAMERA
                        else CameraSelector.DEFAULT_FRONT_CAMERA
                    camera.bindToLifecycle(activity, selector, cameraPreview, analysis)
                }.onFailure { onError("无法启用相机，请手动输入配对信息") }
            }
        }, main)
        onDispose {
            closed.set(true)
            analysis.clearAnalyzer()
            if (provider.isDone) runCatching { provider.get().unbind(cameraPreview, analysis) }
            executor.shutdown()
        }
    }
}

private fun readQr(frame: ImageProxy): String? {
    val plane = frame.planes.firstOrNull() ?: return null
    val buffer = plane.buffer
    val offset = buffer.position()
    val width = frame.width
    val height = frame.height
    val pixels = ByteArray(width * height)
    for (row in 0 until height) {
        val start = offset + row * plane.rowStride
        for (x in 0 until width) {
            val index = start + x * plane.pixelStride
            if (index >= buffer.limit()) return null
            pixels[row * width + x] = buffer.get(index)
        }
    }
    val luminance = PlanarYUVLuminanceSource(pixels, width, height, 0, 0, width, height, false)
    return try { QRCodeReader().decode(BinaryBitmap(HybridBinarizer(luminance))).text }
    catch (_: ReaderException) { null }
}
