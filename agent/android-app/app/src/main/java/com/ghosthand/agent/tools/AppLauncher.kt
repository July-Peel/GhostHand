package com.ghosthand.agent.tools

import android.content.Context
import android.content.Intent
import android.icu.text.Transliterator
import android.os.Build
import com.ghosthand.agent.ipc.*
import com.topjohnwu.superuser.Shell
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.*

internal class AppLauncher(private val context: Context) {
    private val transliterator by lazy {
        if (Build.VERSION.SDK_INT >= 29) runCatching { Transliterator.getInstance("Han-Latin; Latin-ASCII") }.getOrNull()
        else null
    }

    private fun pinyin(label: String): String {
        if (Build.VERSION.SDK_INT < 29) return label.lowercase()
        return (transliterator?.transliterate(label) ?: label).filter { it.isLetterOrDigit() }.lowercase()
    }

    private data class App(val label: String, val packageName: String)

    suspend fun launch(args: JsonObject): JsonObject {
        if (args.string("cwd").isNotBlank() || args.boolean("run_as_admin")) {
            throw ToolError("E_CAP_UNSUPPORTED")
        }
        val search = args.string("name_or_path").trim()
        val manager = context.packageManager
        val launcher = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        val apps = manager.queryIntentActivities(launcher, 0)
            .map { App(it.loadLabel(manager).toString(), it.activityInfo.packageName) }
            .distinctBy { it.packageName }
        val exact = apps.filter { it.label.equals(search, ignoreCase = true) || it.packageName.equals(search, ignoreCase = true) }
        val normalized = pinyin(search)
        val pinyinExact = if (normalized.isEmpty()) emptyList() else apps.filter { pinyin(it.label) == normalized }
        val matches = exact.ifEmpty { pinyinExact }.ifEmpty {
            apps.filter {
                it.label.contains(search, ignoreCase = true) || it.packageName.contains(search, ignoreCase = true) ||
                    search.all { char -> char.isLetterOrDigit() || char.isWhitespace() } &&
                    normalized.isNotEmpty() && pinyin(it.label).contains(normalized)
            }
        }
        if (matches.isEmpty()) {
            // Root 模式下允许按包名直接尝试启动（兼容未在 queryIntentActivities 暴露的系统应用）。
            if (AndroidOpsHandlers.rootAvailable() && packageNameRegex.matches(search)) {
                val started = launchViaRoot(search, null, args.string("args"))
                if (started) {
                    return buildJsonObject {
                        put("status", "ok")
                        put("package", search)
                        put("name", search)
                    }
                }
            }
            throw ToolError("未找到应用：$search")
        }
        if (matches.size > 1) return buildJsonObject {
            put("status", "ambiguous")
            put("candidates", buildJsonArray {
                for (app in matches.take(12)) add(buildJsonObject {
                    put("name", app.label)
                    put("package", app.packageName)
                })
            })
        }
        val selected = matches.single()
        val intent = manager.getLaunchIntentForPackage(selected.packageName)
        val extraArgs = args.string("args")

        // Root 最优先：通过 `am start` / `monkey` 后台拉起应用，绕过 Android 后台启动限制（无需无障碍）。
        if (AndroidOpsHandlers.rootAvailable()) {
            val component = intent?.component?.flattenToShortString()
            if (launchViaRoot(selected.packageName, component, extraArgs)) {
                return buildJsonObject {
                    put("status", "ok")
                    put("package", selected.packageName)
                    put("name", selected.label)
                }
            }
        }

        // 无 Root 或 Root 失败时回退标准 startActivity。
        val fallbackIntent = intent ?: throw ToolError("应用没有可启动的入口")
        fallbackIntent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        extraArgs.takeIf { it.isNotBlank() }?.let { fallbackIntent.putExtra("ghosthand_args", it) }
        context.startActivity(fallbackIntent)
        return buildJsonObject {
            put("status", "ok")
            put("package", selected.packageName)
            put("name", selected.label)
        }
    }

    private suspend fun launchViaRoot(packageName: String, component: String?, extraArgs: String): Boolean =
        withContext(Dispatchers.IO) {
            val quotedPkg = shellQuote(packageName)
            val argFlag = extraArgs.takeIf { it.isNotBlank() }?.let { " --es ghosthand_args ${shellQuote(it)}" }.orEmpty()
            if (!component.isNullOrBlank()) {
                val res = Shell.cmd("am start --user current -n ${shellQuote(component)}$argFlag").exec()
                if (res.isSuccess && res.err.none { it.contains("Error", ignoreCase = true) }) {
                    return@withContext true
                }
            }
            Shell.cmd("monkey -p $quotedPkg -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1").exec().isSuccess
        }

    private fun shellQuote(raw: String): String = "'" + raw.replace("'", "'\\''") + "'"

    private companion object {
        val packageNameRegex = Regex("^[A-Za-z][A-Za-z0-9_]*(\\.[A-Za-z][A-Za-z0-9_]*)+$")
    }
}
