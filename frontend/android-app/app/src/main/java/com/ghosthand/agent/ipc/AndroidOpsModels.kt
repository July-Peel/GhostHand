// Android 原生运维 RPC 响应与能力声明数据模型定义（对齐 Doc 08 第 5/8 节）。
package com.ghosthand.agent.ipc

import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * 统一的 Android 运维 RPC 结构化结果模型，确保未知方法或权限不足不会导致 IPC 断开。
 */
internal data class AndroidOpsOutcome(
    /** 操作当前阶段是否成功受理或完成。 */
    val ok: Boolean,
    /** 稳定机器可读错误码或状态码（如 ok / accepted / permission_denied / unsupported_platform / method_not_supported）。 */
    val code: String,
    /** 执行阶段说明。 */
    val stage: String,
    /** 人类可读状态描述。 */
    val message: String,
    /** 可选附加数据字段。 */
    val detail: JsonObject? = null,
) {
    /** 将结果模型序列化为与 Core JSON-RPC 2.0 兼容的响应对象。 */
    fun toJsonObject(): JsonObject = buildJsonObject {
        put("ok", ok)
        put("success", ok)
        put("code", code)
        put("stage", stage)
        put("message", message)
        if (!ok) {
            put("error", code)
        }
        if (detail != null) {
            put("data", detail)
        }
    }
}
