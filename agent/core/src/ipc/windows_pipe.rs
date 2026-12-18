//! Windows Named Pipe (`\\.\pipe\ghosthand-core`) registration handshake and session guard
//! compatible with C# `GhostHand.Helper.exe` (Stage 4 C02).

use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

pub const WINDOWS_PIPE_NAME: &str = r"\\.\pipe\ghosthand-core";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsHelperRegistration {
    pub nonce: String,
    pub session_id: u32,
    pub pid: u32,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub mcp: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsHelperRegisterReply {
    pub ok: bool,
    pub session_id: u32,
}

/// Validate C# Helper registration nonce and Windows session ownership before enabling capabilities.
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
        if reg.session_id != sid {
            return Err("windows helper session mismatch");
        }
    }
    if reg.pid == 0 {
        return Err("invalid helper process id");
    }
    Ok(WindowsHelperRegisterReply {
        ok: true,
        session_id: reg.session_id,
    })
}
