//! 多轮 LLM 会话补充上下文（快捷指令结果游标、上一张图片与模型切换历史）的数据模型定义。

use serde_json::Value;

/// 从 `chat_messages` 读取到的快捷指令结果摘要及推进后的游标模型。
#[derive(Debug, Clone, Default)]
pub struct QuickCommandNotesResult {
    /// 按时间正序整理好的快捷指令结果补充文本列表。
    pub notes: Vec<String>,
    /// 本批读取到的最大消息 ID，仅在本轮提交成功时持久化为新游标。
    pub latest_message_id: i64,
}

/// 紧邻上一条消息中可复用的视觉附件结果模型。
#[derive(Debug, Clone)]
pub struct PreviousVisualAttachment {
    /// 符合 OpenAI Responses `input_image` 结构的图片内容块列表。
    pub image_parts: Vec<Value>,
    /// 追加到用户提示词尾部的来源说明。
    pub note: String,
}
