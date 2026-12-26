package com.ghosthand.agent.ipc

import kotlinx.serialization.json.*

internal fun JsonObject.string(key: String, default: String = ""): String =
    (this[key] as? JsonPrimitive)?.contentOrNull ?: default

internal fun JsonObject.number(key: String, default: Int = 0): Int =
    (this[key] as? JsonPrimitive)?.intOrNull ?: default

internal fun JsonObject.boolean(key: String, default: Boolean = false): Boolean =
    (this[key] as? JsonPrimitive)?.booleanOrNull ?: default

internal fun JsonObject.obj(key: String): JsonObject = this[key] as? JsonObject ?: JsonObject(emptyMap())
internal fun JsonObject.array(key: String): JsonArray = this[key] as? JsonArray ?: JsonArray(emptyList())
internal fun numbers(vararg values: Int): JsonArray = JsonArray(values.map(::JsonPrimitive))

internal fun rpc(id: Int = 0, method: String = "", params: JsonObject? = null, result: JsonElement? = null) =
    buildJsonObject {
        put("jsonrpc", "2.0")
        if (id > 0) put("id", id)
        if (method.isNotEmpty()) put("method", method)
        if (params != null) put("params", params)
        if (result != null) put("result", result)
    }

internal class ToolError(message: String) : IllegalStateException(message)
