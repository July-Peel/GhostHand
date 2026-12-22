//! 大脑调度器与 OpenAI Responses 会话持久化数据模型（模型与执行方法严格分离）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 模型单轮返回的工具调用请求模型。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrainToolCall {
    pub call_id: String,
    pub api_name: String,
    pub tool_name: String,
    pub arguments: Value,
}

/// OpenAI Responses 单轮推理输出与 Token 用量模型。
#[derive(Debug, Clone)]
pub struct BrainTurnOutcome {
    pub text: String,
    pub calls: Vec<BrainToolCall>,
    pub input_tokens: i64,
    pub cached_tokens: i64,
    pub output_tokens: i64,
}

/// 持久化于 `device_llm_sessions` 表中的设备级多轮对话上下文模型。
#[derive(Debug, Clone, Default)]
pub struct PersistedLlmSession {
    pub session_id: String,
    /// 与旧版数据库一致。-1 未知，0 不支持，1 支持。
    pub compact_supported: i64,
    pub cache_key_supported: i64,
    pub endpoint: String,
    pub model: String,
    pub instructions_hash: String,
    pub tools_hash: String,
    pub input_items: Vec<Value>,
    pub turn_starts: Vec<usize>,
    pub turn_count: i64,
    pub compaction_count: i64,
    pub last_input_tokens: i64,
    pub last_cached_tokens: i64,
    pub total_input_tokens: i64,
    pub total_cached_tokens: i64,
    pub total_output_tokens: i64,
    /// 已注入到模型上下文中的最后一条快捷指令结果消息 ID 游标。
    pub quick_message_id: i64,
}
