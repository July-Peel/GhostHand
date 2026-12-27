//! MCP tool, resource, and call/result wire definitions matching `proto/mcp.go`.

use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};

use crate::wire::TaskState;

pub const BRAIN_TASK_CAPABILITY: &str = "brain.react";
pub const MAX_TOOL_ARGS_SIZE: usize = 128 << 10;
pub const MAX_TOOL_DATA_SIZE: usize = 256 << 10;

pub const TOOL_STATUS: &str = "device.get_status";
pub const TOOL_INSPECT: &str = "ui.inspect";
pub const TOOL_OBSERVE: &str = "screen.observe";
pub const TOOL_CLICK: &str = "ui.click";
pub const TOOL_INPUT: &str = "ui.input_text";
pub const TOOL_KEY: &str = "ui.press_key";
pub const TOOL_SCROLL: &str = "ui.scroll_swipe";
pub const TOOL_LAUNCH: &str = "app.launch";
pub const TOOL_PROCESSES: &str = "process.list";
pub const TOOL_PROCESS_MANAGE: &str = "process.manage";
pub const TOOL_WINDOWS: &str = "window.list";
pub const TOOL_WINDOW_CONTROL: &str = "window.control";
pub const TOOL_WAIT: &str = "ui.wait_for";
pub const TOOL_SHELL_EXEC: &str = "shell.exec";
pub const TOOL_SCRIPT_RUN: &str = "script.run";
pub const TOOL_TERMINAL_OPEN: &str = "terminal.open";
pub const TOOL_FS_LIST: &str = "fs.list";
pub const TOOL_FS_READ: &str = "fs.read";
pub const TOOL_FS_WRITE: &str = "fs.write";
pub const TOOL_FS_MANAGE: &str = "fs.manage";
pub const TOOL_CLIPBOARD: &str = "clipboard.manage";
pub const TOOL_POWER_SCREEN: &str = "device.power_screen";
pub const TOOL_CONFIRM: &str = "human.confirm";

pub const TOOL_SSH_CONNECT: &str = "ssh.connect";
pub const TOOL_SSH_DISCONNECT: &str = "ssh.disconnect";
pub const TOOL_DESKTOP_RDP: &str = "desktop.rdp";
pub const TOOL_PROBE_METRICS: &str = "probe.metrics";
pub const TOOL_DEVICE_OPS: &str = "device.ops";

pub const TOOL_BROWSER_EXT_MANAGE: &str = "browser.ext_manage";
pub const TOOL_BROWSER_TABS: &str = "browser.tabs";
pub const TOOL_BROWSER_INSPECT: &str = "browser.inspect";
pub const TOOL_BROWSER_READ: &str = "browser.read";
pub const TOOL_BROWSER_ACT: &str = "browser.act";
pub const TOOL_BROWSER_EVAL: &str = "browser.eval";

pub const TOOL_MUSIC_SEARCH: &str = "music.search";
pub const TOOL_MUSIC_DOWNLOAD: &str = "music.download";
pub const TOOL_MUSIC_PLAY: &str = "music.play";
pub const TOOL_MUSIC_CONTROL: &str = "music.control";
pub const TOOL_TTS_SPEAK: &str = "tts.speak";
pub const TOOL_TTS_CONTROL: &str = "tts.control";
pub const TOOL_TTS_VOICES: &str = "tts.voices";

/// 对齐 Go 1.0 `workbench.toolTimeout`：按工具与参数计算单次工具调用的等待时长（秒）。
/// music.download 180s、music.play 120s、browser.act 截图 95s、shell/script 取
/// max(75, timeout_sec+20)（script 无 timeout 时 140s），其余默认 75s。
pub fn tool_timeout_secs(tool: &str, args: &[u8]) -> u64 {
    if tool == TOOL_MUSIC_DOWNLOAD {
        return 180;
    }
    if tool == TOOL_MUSIC_PLAY {
        return 120;
    }
    let mut timeout = 75u64;
    if tool == TOOL_BROWSER_ACT {
        if let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(args) {
            if matches!(
                fields.get("action").and_then(Value::as_str),
                Some("screenshot_element" | "screenshot_tab")
            ) {
                return 95;
            }
        }
    }
    if tool == TOOL_SHELL_EXEC || tool == TOOL_SCRIPT_RUN {
        let parsed_timeout = serde_json::from_slice::<Value>(args)
            .ok()
            .and_then(|value| value.get("timeout_sec").and_then(Value::as_u64));
        if let Some(secs) = parsed_timeout.filter(|secs| *secs > 0) {
            // 与参数校验中的 600 秒上限保持一致，校验前也能安全计算等待时长。
            timeout = timeout.max(secs.min(600) + 20);
        } else if tool == TOOL_SCRIPT_RUN {
            timeout = 140;
        }
    }
    timeout
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MCPTool {
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "description")]
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Box<RawValue>,
    #[serde(rename = "riskLevel")]
    pub risk_level: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MCPResource {
    #[serde(rename = "uri")]
    pub uri: String,
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDisplay {
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "title")]
    pub title: String,
    #[serde(rename = "step_index")]
    pub step_index: i32,
    #[serde(rename = "step_total")]
    pub step_total: i32,
    #[serde(rename = "step_name")]
    pub step_name: String,
    #[serde(rename = "state")]
    pub state: TaskState,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MCPCall {
    #[serde(rename = "call_id")]
    pub call_id: String,
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "tool_name")]
    pub tool_name: String,
    #[serde(rename = "arguments")]
    pub arguments: Box<RawValue>,
    #[serde(rename = "display")]
    pub display: TaskDisplay,
    #[serde(rename = "approved", default, skip_serializing_if = "is_false")]
    pub approved: bool,
    #[serde(rename = "window_id", default, skip_serializing_if = "String::is_empty")]
    pub window_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MCPResult {
    #[serde(rename = "call_id")]
    pub call_id: String,
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "data", default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Box<RawValue>>,
    #[serde(rename = "attachment_id", default, skip_serializing_if = "String::is_empty")]
    pub attachment_id: String,
    #[serde(rename = "error", default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}
