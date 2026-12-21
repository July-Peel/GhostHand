//! Interactive terminal frames carried with seq=0, ack=0 matching `proto/terminal.go`.

use serde::{Deserialize, Serialize};

pub const TERMINAL_CHUNK_SIZE: usize = 16 << 10;
pub const MAX_TERMINAL_SESSIONS: usize = 8;
pub const MAX_TERMINAL_FRAME_SIZE: usize = 6 * TERMINAL_CHUNK_SIZE + (1 << 10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalShell {
    Cmd,
    Powershell,
    Sh,
}

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalFrame {
    #[serde(rename = "session_id")]
    pub session_id: String,
    #[serde(rename = "target_device_id", default, skip_serializing_if = "String::is_empty")]
    pub target_device_id: String,
    #[serde(rename = "generation", default, skip_serializing_if = "is_zero_u64")]
    pub generation: u64,
    #[serde(rename = "shell", default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<TerminalShell>,
    #[serde(rename = "cols", default, skip_serializing_if = "is_zero_i32")]
    pub cols: i32,
    #[serde(rename = "rows", default, skip_serializing_if = "is_zero_i32")]
    pub rows: i32,
    #[serde(rename = "data", default, skip_serializing_if = "String::is_empty")]
    pub data: String,
    #[serde(rename = "exit_code", default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(rename = "error", default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

pub fn clamp_terminal_dimensions(cols: i32, rows: i32) -> (i32, i32) {
    (cols.clamp(20, 500), rows.clamp(5, 200))
}
