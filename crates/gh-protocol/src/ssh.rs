//! SSH relay wire payloads and state machine types matching `proto/ssh.go` (Doc 08 §3).

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::wire::ConnState;

pub const SSH_AUTH_PASSWORD: &str = "password";
pub const SSH_AUTH_PRIVATE_KEY: &str = "private_key";

/// SSH 连接与认证专用稳定错误码常量。
pub const E_SSH_HOST_KEY_UNCONFIRMED: &str = "E_SSH_HOST_KEY_UNCONFIRMED";
pub const E_SSH_HOST_KEY_MISMATCH: &str = "E_SSH_HOST_KEY_MISMATCH";
pub const E_SSH_AUTH_FAILED: &str = "E_SSH_AUTH_FAILED";
pub const E_SSH_PRIVATE_KEY_INVALID: &str = "E_SSH_PRIVATE_KEY_INVALID";
pub const E_SSH_KEEPALIVE_TIMEOUT: &str = "E_SSH_KEEPALIVE_TIMEOUT";
pub const E_SSH_KEX_UNSUPPORTED: &str = "E_SSH_KEX_UNSUPPORTED";
pub const E_SSH_LOCAL_SETUP: &str = "E_SSH_LOCAL_SETUP";
pub const E_SSH_DISCONNECTED: &str = "E_SSH_DISCONNECTED";
pub const E_SSH_SFTP_UNAVAILABLE: &str = "E_SSH_SFTP_UNAVAILABLE";
pub const E_SSH_RELAY_UNSUPPORTED: &str = "E_SSH_RELAY_UNSUPPORTED";
pub const E_SSH_REMOTE_FAILED: &str = "E_SSH_REMOTE_FAILED";

/// SSH 受管会话细粒度生命周期阶段枚举（对齐 Doc 08 §3.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshSessionPhase {
    Connecting,
    AwaitingHostKey,
    Authenticating,
    Ready,
    Reconnecting,
    Closed,
    Failed,
}

impl SshSessionPhase {
    /// 返回阶段的规范字符串表示。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::AwaitingHostKey => "awaiting_host_key",
            Self::Authenticating => "authenticating",
            Self::Ready => "ready",
            Self::Reconnecting => "reconnecting",
            Self::Closed => "closed",
            Self::Failed => "failed",
        }
    }
}

/// 规范化 SSH 主机密钥指纹（统一去除首尾空白与重复前缀，确保比对确定性）。
pub fn normalize_host_key_fingerprint(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(rest) = trimmed.strip_prefix("SHA256:") {
        format!("SHA256:{}", rest.trim().trim_end_matches('='))
    } else if let Some(rest) = trimmed.strip_prefix("sha256:") {
        format!("SHA256:{}", rest.trim().trim_end_matches('='))
    } else {
        trimmed.to_owned()
    }
}

/// ssh-keyscan may return a host's keys in a different order on every connection.
/// On a mismatch, return the first observation so the caller can report the change.
pub fn select_ssh_host_key(output: &[u8], expected_fp: &str) -> Option<(String, String)> {
    use base64::{engine::general_purpose::{STANDARD, STANDARD_NO_PAD}, Engine as _};
    use sha2::{Digest, Sha256};

    let mut first = None;
    for line in String::from_utf8_lossy(output).lines().map(str::trim) {
        if line.starts_with('#') {
            continue;
        }
        let Some(blob) = line.split_whitespace().nth(2).and_then(|s| STANDARD.decode(s).ok()) else {
            continue;
        };
        let fp = format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(blob)));
        if expected_fp.is_empty() || expected_fp == fp {
            return Some((line.to_owned(), fp));
        }
        first.get_or_insert_with(|| (line.to_owned(), fp));
    }
    first
}

#[test]
fn ssh_host_key_selection_is_stable_across_reordered_results() {
    let first = select_ssh_host_key(b"host ssh-ed25519 YWJj", "").unwrap();
    let reordered = b"# comment\nhost ssh-rsa ZGVm\nhost ssh-ed25519 YWJj";
    assert_eq!(select_ssh_host_key(reordered, &first.1).unwrap(), first);
    assert_ne!(select_ssh_host_key(b"host ssh-rsa ZGVm", &first.1).unwrap().1, first.1);
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshConnectPayload {
    #[serde(rename = "ssh_device_id", alias = "device_id")]
    pub ssh_device_id: String,
    #[serde(rename = "attempt_id", default, skip_serializing_if = "String::is_empty")]
    pub attempt_id: String,
    #[serde(rename = "generation", default, skip_serializing_if = "is_zero_u64")]
    pub generation: u64,
    #[serde(rename = "host")]
    pub host: String,
    #[serde(rename = "port")]
    pub port: u16,
    #[serde(rename = "username")]
    pub username: String,
    #[serde(rename = "auth_kind")]
    pub auth_kind: String,
    #[serde(rename = "secret", default)]
    pub secret: String,
    #[serde(rename = "host_key_fp", default, skip_serializing_if = "String::is_empty")]
    pub host_key_fp: String,
    #[serde(rename = "confirm_host_key", default, skip_serializing_if = "is_false")]
    pub confirm_host_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshDisconnectPayload {
    #[serde(rename = "ssh_device_id", alias = "device_id")]
    pub ssh_device_id: String,
    #[serde(rename = "generation", default, skip_serializing_if = "is_zero_u64")]
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshStatePayload {
    #[serde(rename = "ssh_device_id")]
    pub ssh_device_id: String,
    #[serde(rename = "attempt_id", default, skip_serializing_if = "String::is_empty")]
    pub attempt_id: String,
    #[serde(rename = "generation", default, skip_serializing_if = "is_zero_u64")]
    pub generation: u64,
    #[serde(rename = "state")]
    pub state: ConnState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sftp_available: Option<bool>,
    #[serde(rename = "phase", default, skip_serializing_if = "String::is_empty")]
    pub phase: String,
    #[serde(rename = "os_version", default, skip_serializing_if = "String::is_empty")]
    pub os_version: String,
    #[serde(rename = "arch", default, skip_serializing_if = "String::is_empty")]
    pub arch: String,
    #[serde(rename = "host_key_fp", default, skip_serializing_if = "String::is_empty")]
    pub host_key_fp: String,
    #[serde(rename = "error", default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshMcpCallPayload {
    #[serde(rename = "call_id")]
    pub call_id: String,
    #[serde(rename = "target_device_id")]
    pub target_device_id: String,
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "generation", default, skip_serializing_if = "is_zero_u64")]
    pub generation: u64,
    #[serde(rename = "tool_name")]
    pub tool_name: String,
    #[serde(rename = "arguments")]
    pub arguments: Box<RawValue>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub timeout_sec: u64,
    #[serde(rename = "approved", default, skip_serializing_if = "is_false")]
    pub approved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshMcpResultPayload {
    #[serde(rename = "call_id")]
    pub call_id: String,
    #[serde(rename = "target_device_id")]
    pub target_device_id: String,
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "generation", default, skip_serializing_if = "is_zero_u64")]
    pub generation: u64,
    #[serde(rename = "data", default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Box<RawValue>>,
    #[serde(rename = "error", default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[test]
fn relay_messages_are_ephemeral_and_round_trip() {
    use crate::{Envelope, MessageType::*};
    for kind in [SshConnect, SshDisconnect, SshState, SshMcpCall, SshMcpResult, FileRequest, FileResult,
                 TerminalOpen, TerminalInput, TerminalResize, TerminalClose, TerminalOutput, TerminalExit] {
        let frame = Envelope::new(kind.clone(), &serde_json::json!({})).unwrap();
        let decoded: Envelope = serde_json::from_slice(&serde_json::to_vec(&frame).unwrap()).unwrap();
        assert_eq!(decoded.msg_type, kind);
        assert_eq!(decoded.seq, 0);
        decoded.validate().unwrap();
    }
}
