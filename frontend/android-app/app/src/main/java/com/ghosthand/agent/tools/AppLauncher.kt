package com.ghosthand.agent.tools

import android.content.Context
import android.content.Intent
import android.icu.text.Transliterator
import android.os.Build
import com.ghosthand.agent.ipc.*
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

    fun launch(args: JsonObject): JsonObject {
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
        if (matches.isEmpty()) throw ToolError("未找到应用：$search")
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
            ?: throw ToolError("应用没有可启动的入口")
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        args.string("args").takeIf { it.isNotBlank() }?.let { intent.putExtra("ghosthand_args", it) }
        context.startActivity(intent)
        return buildJsonObject {
            put("status", "ok")
            put("package", selected.packageName)
            put("name", selected.label)
        }
    }
}
