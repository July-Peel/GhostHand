//! 交互终端 WebSocket 转发相关数据模型（模型与业务逻辑严格分离）。

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// 服务端推送给浏览器终端前端的事件帧模型（对齐 Go `agents.TerminalEvent`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalWsEvent {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// 浏览器发往服务端的终端输入与尺寸变更指令模型（对齐 Go `api.terminalCommand`）。
#[derive(Debug, Clone, Deserialize)]
pub struct TerminalWsCommand {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub data: String,
    #[serde(default)]
    pub cols: i32,
    #[serde(default)]
    pub rows: i32,
}

/// 终端 WebSocket 建连查询参数模型（`?shell=powershell&cols=120&rows=32`）。
#[derive(Debug, Clone, Deserialize)]
pub struct TerminalWsQuery {
    #[serde(default)]
    pub shell: String,
    #[serde(default = "default_terminal_cols")]
    pub cols: i32,
    #[serde(default = "default_terminal_rows")]
    pub rows: i32,
}

/// 返回终端默认列数 120。
fn default_terminal_cols() -> i32 {
    120
}

/// 返回终端默认行数 32。
fn default_terminal_rows() -> i32 {
    32
}

/// 已预留并绑定到在线 Agent 会话的交互终端句柄。
pub struct ReservedTerminalSession {
    pub session_id: String,
    pub device_id: String,
    pub events_rx: mpsc::Receiver<TerminalWsEvent>,
}
