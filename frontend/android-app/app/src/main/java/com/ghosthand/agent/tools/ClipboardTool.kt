package com.ghosthand.agent.tools

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.widget.TextView
import com.ghosthand.agent.ipc.AndroidOpsHandlers
import com.ghosthand.agent.ipc.ToolError
import com.ghosthand.agent.ipc.string
import com.topjohnwu.superuser.Shell
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.*

internal class ClipboardTool(private val context: Context) {
    private val clipboard = requireNotNull(context.getSystemService(ClipboardManager::class.java))

    fun set(text: String) {
        clipboard.setPrimaryClip(ClipData.newPlainText("GhostHand", text))
    }

    suspend fun manage(args: JsonObject): JsonObject {
        val value = when (args.string("action")) {
            "get" -> readWithFocus()
            "set" -> {
                set(args.string("text"))
                null
            }
            "clear" -> {
                clipboard.clearPrimaryClip()
                null
            }
            else -> throw ToolError("E_CAP_UNSUPPORTED")
        }
        return buildJsonObject {
            put("status", "ok")
            if (value != null) put("text", value)
        }
    }

    private suspend fun readWithFocus(): String {
        if (android.os.Build.VERSION.SDK_INT < 29) return readClipboard(context)
        val deferred = CompletableDeferred<String>()
        if (!ClipboardActivity.pending.compareAndSet(null, deferred)) throw ToolError("E_BUSY")
        try {
            // Root 最优先：先放行 READ_CLIPBOARD 并通过 `am start` 后台拉起透明聚焦窗口读取剪贴板，
            // 避免 Android 10+ 后台启动 Activity 受限而依赖无障碍服务。
            val launchedByRoot = if (AndroidOpsHandlers.rootAvailable()) {
                withContext(Dispatchers.IO) {
                    Shell.cmd(
                        "appops set --user 0 ${context.packageName} READ_CLIPBOARD allow >/dev/null 2>&1; " +
                            "am start --user current -n ${context.packageName}/.tools.ClipboardActivity",
                    ).exec().isSuccess
                }
            } else {
                false
            }
            if (!launchedByRoot) {
                context.startActivity(Intent(context, ClipboardActivity::class.java)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            }
            return withTimeoutOrNull(3_000) { deferred.await() }
                ?: throw ToolError("Android 未授予前台剪贴板访问，请在设备上重试")
        } finally {
            ClipboardActivity.pending.compareAndSet(deferred, null)
            deferred.cancel()
        }
    }
}

private fun readClipboard(context: Context): String {
    val data = requireNotNull(context.getSystemService(ClipboardManager::class.java)).primaryClip ?: return ""
    if (data.itemCount == 0) return ""
    return data.getItemAt(0).text?.toString()?.take(64_000).orEmpty()
}

class ClipboardActivity : Activity() {
    private val close = Runnable { finish() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (pending.get() == null) {
            finish()
            return
        }
        setContentView(TextView(this).apply {
            text = "GhostHand 正在读取剪贴板"
            setPadding(32, 24, 32, 24)
        })
        window.decorView.postDelayed(close, 3_000)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus) return
        pending.get()?.let { request ->
            runCatching { readClipboard(this) }
                .onSuccess { request.complete(it) }
                .onFailure { request.completeExceptionally(it) }
        }
        finish()
    }

    override fun onDestroy() {
        window.decorView.removeCallbacks(close)
        super.onDestroy()
    }

    internal companion object {
        val pending = AtomicReference<CompletableDeferred<String>?>(null)
    }
}
