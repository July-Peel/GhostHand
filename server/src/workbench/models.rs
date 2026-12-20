//! 工作台任务、快捷指令、截图票据与大脑调度数据模型（模型与业务逻辑严格分离）。

use gh_protocol::Lane;
use serde::{Deserialize, Serialize};

/// 节点通过 `upload.request` 向控制器申请截图上传票据的线协议载荷（对齐 Go `proto.ScreenshotRequest`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenshotRequestPayload {
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "request_id")]
    pub request_id: String,
    #[serde(rename = "upload_id", default, skip_serializing_if = "String::is_empty")]
    pub upload_id: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
}

/// 控制器通过 `upload.ticket` 下发给节点的一次性截图上传票据载荷（对齐 Go `proto.ScreenshotTicket`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenshotTicketPayload {
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "request_id")]
    pub request_id: String,
    #[serde(rename = "token", default, skip_serializing_if = "String::is_empty")]
    pub token: String,
    #[serde(rename = "expires_at", default, skip_serializing_if = "is_zero_i64")]
    pub expires_at: i64,
    #[serde(rename = "attachment_id", default, skip_serializing_if = "String::is_empty")]
    pub attachment_id: String,
    #[serde(rename = "upload_id", default, skip_serializing_if = "String::is_empty")]
    pub upload_id: String,
}

/// 判断 64 位整数是否为 0（用于序列化跳过零值字段）。
fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

/// 快捷指令匹配规则模型。
#[derive(Debug, Clone, Copy)]
pub struct QuickCommandSpec {
    pub slash: &'static str,
    pub title: &'static str,
    pub capability: &'static str,
    pub lane: Lane,
}

/// 提交聊天消息后触发的调度结果模型。
#[derive(Debug, Clone)]
pub struct SubmittedChatOutcome {
    pub message_id: i64,
    pub wake_outbox: bool,
    pub brain_task_id: Option<String>,
}

/// 待大脑工作协程认领执行的任务记录模型。
#[derive(Debug, Clone)]
pub struct BrainTaskRecord {
    pub id: String,
    pub device_id: String,
    pub user_id: i64,
    pub source: String,
    pub prompt: String,
    pub title: String,
    pub platform: String,
    pub auto_approve: bool,
}
