package com.ghosthand.agent.tools

import com.ghosthand.agent.ipc.*
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.*

internal class UiWaiter(private val inspector: UiInspector, private val events: StateFlow<Long>) {
    suspend fun waitFor(args: JsonObject, ensureUnlocked: () -> Unit): JsonObject {
        val disappear = args.string("state") == "disappear"
        val timeout = args.number("timeout_ms", 5_000).coerceIn(500, 30_000)
        val text = args.string("text_contains")
        val role = args.string("role")
        val title = args.string("window_title_contains")
        val snapshot = withTimeoutOrNull(timeout.toLong()) {
            while (true) {
                ensureUnlocked()
                val event = events.value
                val frame = try {
                    inspector.inspect(buildJsonObject {
                        if (text.isNotBlank()) put("filter_text", text)
                    }, retain = false)
                } catch (_: ToolError) {
                    null
                }
                val matching = frame?.array("elements")?.firstOrNull {
                    val element = it.jsonObject
                    (role.isBlank() || element.string("role").equals(role, ignoreCase = true)) &&
                        (text.isBlank() || element.string("name").contains(text, ignoreCase = true) ||
                            element.string("value").contains(text, ignoreCase = true))
                }
                val titleMatches = frame != null && frame.string("window_title").contains(title, ignoreCase = true)
                val matched = titleMatches && ((text.isBlank() && role.isBlank()) || matching != null)
                if (matched != disappear) {
                    return@withTimeoutOrNull buildJsonObject {
                        put("matched", true)
                        put("state", if (disappear) "disappear" else "appear")
                        frame?.let {
                            put("window_id", it.string("window_id"))
                            put("window_title", it.string("window_title"))
                        }
                        if (matching != null) put("element", matching)
                    }
                }
                withTimeoutOrNull(250) { events.first { it != event } }
            }
            @Suppress("UNREACHABLE_CODE")
            null
        }
        return snapshot ?: throw ToolError("E_TIMEOUT")
    }
}
