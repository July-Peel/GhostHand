//! Windows Named Pipe (`\\.\pipe\ghosthand-core`) registration handshake and session guard
//! compatible with C# `GhostHand.Helper.exe` (Stage 4 C02).

use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

pub const WINDOWS_PIPE_NAME: &str = r"\\.\pipe\ghosthand-core";

/// Windows C# Helper 空闲心跳建议间隔（秒，C# 端接受 `30..=60`）。
pub const WINDOWS_HELPER_IDLE_HEARTBEAT_SEC: u32 = 45;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsHelperRegistration {
    pub nonce: String,
    #[serde(default)]
    pub session_id: u32,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub tasks: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub audio_queue: bool,
    #[serde(default)]
    pub mcp: bool,
    #[serde(default)]
    pub browser_bridge: bool,
    #[serde(default)]
    pub lock_desktop: bool,
    #[serde(default)]
    pub methods: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsHelperRegisterReply {
    pub ok: bool,
    pub result: bool,
    pub idle_heartbeat_sec: u32,
    pub session_id: u32,
}

/// 校验 C# `GhostHand.Helper.exe` 的注册随机串与可选 Windows 会话归属，返回兼容 C# `CoreConnection.cs` 的握手回执。
pub fn verify_windows_helper_registration(
    expected_nonce: &str,
    expected_session_id: Option<u32>,
    reg: &WindowsHelperRegistration,
) -> Result<WindowsHelperRegisterReply, &'static str> {
    if expected_nonce.is_empty()
        || expected_nonce.len() != reg.nonce.len()
        || !bool::from(expected_nonce.as_bytes().ct_eq(reg.nonce.as_bytes()))
    {
        return Err("invalid windows helper registration nonce");
    }
    if let Some(sid) = expected_session_id {
        if reg.session_id != 0 && reg.session_id != sid {
            return Err("windows helper session mismatch");
        }
    }
    Ok(WindowsHelperRegisterReply {
        ok: true,
        result: true,
        idle_heartbeat_sec: WINDOWS_HELPER_IDLE_HEARTBEAT_SEC,
        session_id: expected_session_id.unwrap_or(reg.session_id),
    })
}
