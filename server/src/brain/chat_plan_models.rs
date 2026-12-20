//! 随意闲聊与跨设备 `@设备` 引用工具调用规划的数据模型定义。

use serde_json::Value;

/// 单条经过目标解析与边界核验后的规划工具调用模型。
#[derive(Debug, Clone)]
pub struct PlannedChatCall {
    /// 在本轮模型输出中的原始下标，用于并发完成后按原顺序合并结果。
    pub original_index: usize,
    /// 模型生成的工具调用唯一标识。
    pub call_id: String,
    /// 模型侧函数名（下划线形式）。
    pub api_name: String,
    /// 内部规范工具名（点分或服务端工具名）。
    pub tool_name: String,
    /// 目标设备标识（服务端全局工具如 `devices_list` 可为空）。
    pub target_device_id: String,
    /// 剥离寻址字段后的工具参数 JSON。
    pub arguments: Value,
    /// 若目标解析失败或超出授权范围，记录拒绝错误文案，不向任何设备下发。
    pub plan_error: Option<String>,
}
