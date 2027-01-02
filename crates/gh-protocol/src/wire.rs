//! Core WSS envelope, handshake, capability, task, and identity wire types.
//! Mirrors `proto/protocol.go`, `proto/connection.go`, and `proto/task.go`.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use thiserror::Error;

use crate::desktop::DesktopPolicy;
use crate::tools::{MCPResource, MCPTool};

pub const PROTOCOL_VERSION: i32 = 1;
pub const MAX_SCREENSHOT_SIZE: usize = 2 << 20;
pub const AGENT_SOCKET_PATH: &str = "/api/agent/connect";
pub const CORE_UPDATE_PATH: &str = "/api/agent/core-updates/";
pub const CORE_UPDATE_COMPONENT: &str = "core-binary";
pub const ANDROID_APK_UPDATE_COMPONENT: &str = "android-apk";
pub const MAX_RELEASE_SIZE: usize = 96 << 20;
pub const MAX_LOG_SIZE: usize = 8 << 20;
pub const MAX_CORE_UPDATE_SIZE: usize = 256 << 20;

/// Screenshot upload request sent by an agent before it captures a frame.
/// `upload_id` is stable across retries and prevents duplicate attachments.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadRequestPayload {
    pub task_id: String,
    pub request_id: String,
    pub upload_id: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
}

/// Ticket returned by the controller for one screenshot upload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadTicketPayload {
    pub task_id: String,
    pub request_id: String,
    pub upload_id: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    pub attachment_id: String,
}

/// Controller response after an upload has been committed or deduplicated.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadResultPayload {
    pub task_id: String,
    pub upload_id: String,
    pub attachment_id: String,
    pub mime: String,
    pub size: u64,
    pub sha256: String,
}

/// Errors returned during wire encoding, decoding, or token/ID validation.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("json serialization/deserialization failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(i32),
    #[error("invalid envelope id: expected 26-char Crockford ULID")]
    InvalidId,
    #[error("invalid token")]
    InvalidToken,
    #[error("seq=0 is not permitted for message type `{0}`")]
    ZeroSeqNotAllowed(String),
}

/// Message types carried in `Envelope.type`.
///
/// Uses an open `Unknown(String)` variant for forward compatibility so unknown message types
/// from newer peers can be inspected or ignored safely without breaking deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MessageType {
    Hello,
    Welcome,
    Ping,
    Pong,
    CapsReport,
    StateUpdate,
    StateSleeping,
    ConfigUpdate,
    TaskAssign,
    TaskPause,
    TaskResume,
    TaskCancel,
    TaskConfirmReply,
    TaskAccepted,
    TaskProgress,
    TaskHeartbeat,
    TaskConfirmRequest,
    TaskResult,
    UploadRequest,
    UploadTicket,
    FlowSync,
    AgentUpdate,
    AgentRestart,
    AgentRollback,
    AgentUninstall,
    HelperRestart,
    DeviceReboot,
    DeviceWake,
    DeviceScreenOff,
    AndroidApkUpdate,
    LogCollect,
    AgentUpdateResult,
    OperationResult,
    LogReady,
    HelperState,
    McpToolCall,
    McpToolResult,
    McpTaskDisplay,
    McpTaskFinish,
    BrowserExtStatus,
    BrowserExtStatusResult,
    RdpPreflight,
    RdpUnlock,
    RdpLock,
    RdpResult,
    SshConnect,
    SshDisconnect,
    SshState,
    SshMcpCall,
    SshMcpResult,
    FileRequest,
    FileResult,
    SmsRequest,
    SmsResult,
    TerminalOpen,
    TerminalInput,
    TerminalResize,
    TerminalClose,
    TerminalOutput,
    TerminalExit,
    MusicSourceSync,
    MusicSourceSyncResult,
    MusicSourceVerify,
    MusicSourceVerifyResult,
    TtsConfigSync,
    TtsConfigSyncResult,
    // 2.0 Probe extensions (always seq=0)
    ProbeConfigure,
    ProbeApplied,
    ProbeTcpResult,
    ProbeFacts,
    ProbeSample,
    // 2.0 Web Music Job extensions (always seq=0, Stage 3 D07.2)
    MusicRequest,
    MusicAccepted,
    MusicProgress,
    MusicResult,
    /// Unknown forward-compatible message type.
    Other(String),
}

impl MessageType {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Hello => "hello",
            Self::Welcome => "welcome",
            Self::Ping => "ping",
            Self::Pong => "pong",
            Self::CapsReport => "caps.report",
            Self::StateUpdate => "state.update",
            Self::StateSleeping => "state.sleeping",
            Self::ConfigUpdate => "config.update",
            Self::TaskAssign => "task.assign",
            Self::TaskPause => "task.pause",
            Self::TaskResume => "task.resume",
            Self::TaskCancel => "task.cancel",
            Self::TaskConfirmReply => "task.confirm_reply",
            Self::TaskAccepted => "task.accepted",
            Self::TaskProgress => "task.progress",
            Self::TaskHeartbeat => "task.heartbeat",
            Self::TaskConfirmRequest => "task.confirm_request",
            Self::TaskResult => "task.result",
            Self::UploadRequest => "upload.request",
            Self::UploadTicket => "upload.ticket",
            Self::FlowSync => "flow.sync",
            Self::AgentUpdate => "agent.update",
            Self::AgentRestart => "agent.restart",
            Self::AgentRollback => "agent.rollback",
            Self::AgentUninstall => "agent.uninstall",
            Self::HelperRestart => "helper.restart",
            Self::DeviceReboot => "device.reboot",
            Self::DeviceWake => "device.wake",
            Self::DeviceScreenOff => "device.screen_off",
            Self::AndroidApkUpdate => "android.apk_update",
            Self::LogCollect => "log.collect",
            Self::AgentUpdateResult => "agent.update_result",
            Self::OperationResult => "operation.result",
            Self::LogReady => "log.ready",
            Self::HelperState => "helper.state",
            Self::McpToolCall => "mcp.tool_call",
            Self::McpToolResult => "mcp.tool_result",
            Self::McpTaskDisplay => "mcp.task_display",
            Self::McpTaskFinish => "mcp.task_finish",
            Self::BrowserExtStatus => "browser.ext_status",
            Self::BrowserExtStatusResult => "browser.ext_status_result",
            Self::RdpPreflight => "rdp.preflight",
            Self::RdpUnlock => "rdp.unlock",
            Self::RdpLock => "rdp.lock",
            Self::RdpResult => "rdp.result",
            Self::SshConnect => "ssh.connect",
            Self::SshDisconnect => "ssh.disconnect",
            Self::SshState => "ssh.state",
            Self::SshMcpCall => "ssh.mcp_call",
            Self::SshMcpResult => "ssh.mcp_result",
            Self::FileRequest => "files.request",
            Self::FileResult => "files.result",
            Self::SmsRequest => "sms.request",
            Self::SmsResult => "sms.result",
            Self::TerminalOpen => "terminal.open",
            Self::TerminalInput => "terminal.input",
            Self::TerminalResize => "terminal.resize",
            Self::TerminalClose => "terminal.close",
            Self::TerminalOutput => "terminal.output",
            Self::TerminalExit => "terminal.exit",
            Self::MusicSourceSync => "music.source_sync",
            Self::MusicSourceSyncResult => "music.source_sync_result",
            Self::MusicSourceVerify => "music.source_verify",
            Self::MusicSourceVerifyResult => "music.source_verify_result",
            Self::TtsConfigSync => "tts.config_sync",
            Self::TtsConfigSyncResult => "tts.config_sync_result",
            Self::ProbeConfigure => "probe.configure",
            Self::ProbeApplied => "probe.applied",
            Self::ProbeTcpResult => "probe.tcp_result",
            Self::ProbeFacts => "probe.facts",
            Self::ProbeSample => "probe.sample",
            Self::MusicRequest => "music.request",
            Self::MusicAccepted => "music.accepted",
            Self::MusicProgress => "music.progress",
            Self::MusicResult => "music.result",
            Self::Other(s) => s.as_str(),
        }
    }

    pub fn from_wire(s: &str) -> Self {
        match s {
            "hello" => Self::Hello,
            "welcome" => Self::Welcome,
            "ping" => Self::Ping,
            "pong" => Self::Pong,
            "caps.report" => Self::CapsReport,
            "state.update" => Self::StateUpdate,
            "state.sleeping" => Self::StateSleeping,
            "config.update" => Self::ConfigUpdate,
            "task.assign" => Self::TaskAssign,
            "task.pause" => Self::TaskPause,
            "task.resume" => Self::TaskResume,
            "task.cancel" => Self::TaskCancel,
            "task.confirm_reply" => Self::TaskConfirmReply,
            "task.accepted" => Self::TaskAccepted,
            "task.progress" => Self::TaskProgress,
            "task.heartbeat" => Self::TaskHeartbeat,
            "task.confirm_request" => Self::TaskConfirmRequest,
            "task.result" => Self::TaskResult,
            "upload.request" => Self::UploadRequest,
            "upload.ticket" => Self::UploadTicket,
            "flow.sync" => Self::FlowSync,
            "agent.update" => Self::AgentUpdate,
            "agent.restart" => Self::AgentRestart,
            "agent.rollback" => Self::AgentRollback,
            "agent.uninstall" => Self::AgentUninstall,
            "helper.restart" => Self::HelperRestart,
            "device.reboot" => Self::DeviceReboot,
            "device.wake" => Self::DeviceWake,
            "device.screen_off" => Self::DeviceScreenOff,
            "android.apk_update" => Self::AndroidApkUpdate,
            "log.collect" => Self::LogCollect,
            "agent.update_result" => Self::AgentUpdateResult,
            "operation.result" => Self::OperationResult,
            "log.ready" => Self::LogReady,
            "helper.state" => Self::HelperState,
            "mcp.tool_call" => Self::McpToolCall,
            "mcp.tool_result" => Self::McpToolResult,
            "mcp.task_display" => Self::McpTaskDisplay,
            "mcp.task_finish" => Self::McpTaskFinish,
            "browser.ext_status" => Self::BrowserExtStatus,
            "browser.ext_status_result" => Self::BrowserExtStatusResult,
            "rdp.preflight" => Self::RdpPreflight,
            "rdp.unlock" => Self::RdpUnlock,
            "rdp.lock" => Self::RdpLock,
            "rdp.result" => Self::RdpResult,
            "ssh.connect" => Self::SshConnect,
            "ssh.disconnect" => Self::SshDisconnect,
            "ssh.state" => Self::SshState,
            "ssh.mcp_call" => Self::SshMcpCall,
            "ssh.mcp_result" => Self::SshMcpResult,
            "files.request" => Self::FileRequest,
            "files.result" => Self::FileResult,
            "sms.request" => Self::SmsRequest,
            "sms.result" => Self::SmsResult,
            "terminal.open" => Self::TerminalOpen,
            "terminal.input" => Self::TerminalInput,
            "terminal.resize" => Self::TerminalResize,
            "terminal.close" => Self::TerminalClose,
            "terminal.output" => Self::TerminalOutput,
            "terminal.exit" => Self::TerminalExit,
            "music.source_sync" => Self::MusicSourceSync,
            "music.source_sync_result" => Self::MusicSourceSyncResult,
            "music.source_verify" => Self::MusicSourceVerify,
            "music.source_verify_result" => Self::MusicSourceVerifyResult,
            "tts.config_sync" => Self::TtsConfigSync,
            "tts.config_sync_result" => Self::TtsConfigSyncResult,
            "probe.configure" => Self::ProbeConfigure,
            "probe.applied" => Self::ProbeApplied,
            "probe.tcp_result" => Self::ProbeTcpResult,
            "probe.facts" => Self::ProbeFacts,
            "probe.sample" => Self::ProbeSample,
            "music.request" => Self::MusicRequest,
            "music.accepted" => Self::MusicAccepted,
            "music.progress" => Self::MusicProgress,
            "music.result" => Self::MusicResult,
            other => Self::Other(other.to_owned()),
        }
    }

    /// 判断该消息类型是否允许携带 `seq == 0`（严格对齐旧版 Go `hub.go` 与 2.0 探针/音乐扩展）。
    pub fn allows_zero_seq(&self) -> bool {
        matches!(
            self,
            Self::Hello
                | Self::Welcome
                | Self::Ping
                | Self::Pong
                | Self::StateUpdate
                | Self::StateSleeping
                | Self::TaskHeartbeat
                | Self::BrowserExtStatus
                | Self::BrowserExtStatusResult
                | Self::RdpPreflight
                | Self::RdpUnlock
                | Self::RdpLock
                | Self::RdpResult
                | Self::SshConnect
                | Self::SshDisconnect
                | Self::SshState
                | Self::SshMcpCall
                | Self::SshMcpResult
                | Self::MusicSourceSync
                | Self::MusicSourceSyncResult
                | Self::MusicSourceVerify
                | Self::MusicSourceVerifyResult
                | Self::TtsConfigSync
                | Self::TtsConfigSyncResult
                | Self::FileRequest
                | Self::FileResult
                | Self::SmsRequest
                | Self::SmsResult
                | Self::TerminalOpen
                | Self::TerminalInput
                | Self::TerminalResize
                | Self::TerminalClose
                | Self::TerminalOutput
                | Self::TerminalExit
                | Self::ProbeConfigure
                | Self::ProbeApplied
                | Self::ProbeTcpResult
                | Self::ProbeFacts
                | Self::ProbeSample
                | Self::MusicRequest
                | Self::MusicAccepted
                | Self::MusicProgress
                | Self::MusicResult
        )
    }

    /// 判断节点发往服务端的该消息是否允许携带正序号 `seq > 0`（对齐 Go `hub.go` 接收校验）。
    pub fn allows_positive_seq_from_agent(&self) -> bool {
        matches!(
            self,
            Self::CapsReport
                | Self::OperationResult
                | Self::AgentUpdateResult
                | Self::LogReady
                | Self::TaskAccepted
                | Self::TaskProgress
                | Self::TaskHeartbeat
                | Self::TaskResult
                | Self::UploadRequest
                | Self::McpToolResult
        )
    }

    /// Returns true if this is a 2.0 probe frame that must be routed outside outbox/inbox/chat.
    pub fn is_probe_message(&self) -> bool {
        matches!(
            self,
            Self::ProbeConfigure
                | Self::ProbeApplied
                | Self::ProbeTcpResult
                | Self::ProbeFacts
                | Self::ProbeSample
        )
    }

    /// Returns true if this is a 2.0 web music job frame (`music_jobs_v1`).
    pub fn is_music_job_message(&self) -> bool {
        matches!(
            self,
            Self::MusicRequest | Self::MusicAccepted | Self::MusicProgress | Self::MusicResult
        )
    }
}

impl Serialize for MessageType {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for MessageType {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self::from_wire(&s))
    }
}

/// Wire envelope matching `proto.Envelope` in `proto/protocol.go`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    #[serde(rename = "v")]
    pub version: i32,
    #[serde(rename = "type")]
    pub msg_type: MessageType,
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "seq")]
    pub seq: u64,
    #[serde(rename = "ack")]
    pub ack: u64,
    #[serde(rename = "ts")]
    pub timestamp: i64,
    #[serde(rename = "payload")]
    pub payload: Box<RawValue>,
}

impl Envelope {
    /// Construct a new v1 envelope with a fresh 26-char Crockford ULID and current Unix ms timestamp.
    pub fn new<T: Serialize>(msg_type: MessageType, payload: &T) -> Result<Self, ProtocolError> {
        let raw = serde_json::value::to_raw_value(payload)?;
        Ok(Self {
            version: PROTOCOL_VERSION,
            msg_type,
            id: new_id(),
            seq: 0,
            ack: 0,
            timestamp: now_unix_ms(),
            payload: raw,
        })
    }

    /// 校验协议版本、26 字符 ULID 与序号约束。
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.version != PROTOCOL_VERSION {
            return Err(ProtocolError::UnsupportedVersion(self.version));
        }
        if !is_valid_ulid(&self.id) {
            return Err(ProtocolError::InvalidId);
        }
        if self.seq == 0 && !self.msg_type.allows_zero_seq() {
            return Err(ProtocolError::ZeroSeqNotAllowed(
                self.msg_type.as_str().to_owned(),
            ));
        }
        Ok(())
    }

    /// 按 Go `deriveDeviceID` 算法从平台与 `machine_id` 派生 26 字符纯 ULID 设备主键（不带前缀）。
    pub fn derive_device_id(platform: &Platform, machine_id: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(b"ghosthand-device-v1\n");
        hasher.update(platform.as_str().as_bytes());
        hasher.update(b"\n");
        hasher.update(machine_id.as_bytes());
        let sum = hasher.finalize();
        let mut b = [0u8; 16];
        b.copy_from_slice(&sum[..16]);
        b[0] &= 0x7f;
        encode_ulid_bytes(b)
    }

    /// Deserialize the raw JSON payload into a typed struct.
    pub fn parse_payload<'a, T: Deserialize<'a>>(&'a self) -> Result<T, ProtocolError> {
        Ok(serde_json::from_str(self.payload.get())?)
    }
}

/// Canonical error codes shared across Go and Rust.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ErrorCode {
    #[serde(rename = "E_AUTH")]
    Auth,
    #[serde(rename = "E_VERSION")]
    Version,
    #[serde(rename = "E_BUSY")]
    Busy,
    #[serde(rename = "E_CAP_UNSUPPORTED")]
    CapUnsupported,
    #[serde(rename = "E_HELPER_UNAVAILABLE")]
    HelperUnavailable,
    #[serde(rename = "E_DESKTOP_LOCKED")]
    DesktopLocked,
    #[serde(rename = "E_UI_NOT_FOUND")]
    UiNotFound,
    #[serde(rename = "E_TIMEOUT")]
    Timeout,
    #[serde(rename = "E_CANCELLED")]
    Cancelled,
    #[serde(rename = "E_UPLOAD")]
    Upload,
    #[serde(rename = "E_FLOW_INVALID")]
    FlowInvalid,
    #[serde(rename = "E_EXTERNAL_UNKNOWN")]
    ExternalUnknown,
    #[serde(rename = "E_INTERNAL")]
    Internal,
    // Music & TTS codes
    #[serde(rename = "E_MUSIC_NO_SOURCE")]
    MusicNoSource,
    #[serde(rename = "E_MUSIC_NOT_FOUND")]
    MusicNotFound,
    #[serde(rename = "E_MUSIC_RESOLVE_FAILED")]
    MusicResolveFailed,
    #[serde(rename = "E_MUSIC_DOWNLOAD_FAILED")]
    MusicDownloadFailed,
    #[serde(rename = "E_TTS_AUTH_FAILED")]
    TtsAuthFailed,
    #[serde(rename = "E_TTS_SYNTH_FAILED")]
    TtsSynthFailed,
    #[serde(rename = "E_TTS_FILE_UNREADABLE")]
    TtsFileUnreadable,
    #[serde(rename = "E_PLAYER_UNAVAILABLE")]
    PlayerUnavailable,
    #[serde(rename = "E_PLAYBACK_DECODE_FAILED")]
    PlaybackDecodeFailed,
    // RDP codes
    #[serde(rename = "E_RDP_NOT_SUPPORTED")]
    RdpNotSupported,
    #[serde(rename = "E_RDP_DISABLED")]
    RdpDisabled,
    #[serde(rename = "E_RDP_PORT_CLOSED")]
    RdpPortClosed,
    #[serde(rename = "E_RDP_NOT_SERVICE_MODE")]
    RdpNotServiceMode,
    #[serde(rename = "E_RDP_USER_MISMATCH")]
    RdpUserMismatch,
    #[serde(rename = "E_RDP_AUTH_FAILED")]
    RdpAuthFailed,
    #[serde(rename = "E_RDP_BLANK_PASSWORD_RESTRICTED")]
    RdpBlankPasswordRestricted,
    #[serde(rename = "E_RDP_ACCOUNT_LOCKED")]
    RdpAccountLocked,
    #[serde(rename = "E_RDP_ACCESS_DENIED")]
    RdpAccessDenied,
    #[serde(rename = "E_RDP_TSCON_FAILED")]
    RdpTsconFailed,
    #[serde(rename = "E_RDP_TICKET_EXPIRED")]
    RdpTicketExpired,
    #[serde(rename = "E_RDP_TIMEOUT")]
    RdpTimeout,
    #[serde(rename = "E_RDP_CLIENT_UNAVAILABLE")]
    RdpClientUnavailable,
    #[serde(rename = "E_RDP_CERTIFICATE")]
    RdpCertificate,
    #[serde(rename = "E_RDP_FIREWALL")]
    RdpFirewall,
    #[serde(rename = "E_RDP_CONNECTION")]
    RdpConnection,
    // 2.0 Probe codes
    #[serde(rename = "E_PROBE_UNSUPPORTED")]
    ProbeUnsupported,
    #[serde(rename = "E_PROBE_POLICY_DENIED")]
    ProbePolicyDenied,
    #[serde(rename = "E_PROBE_INVALID_CONFIG")]
    ProbeInvalidConfig,
    #[serde(rename = "E_PROBE_REVISION_CONFLICT")]
    ProbeRevisionConflict,
    #[serde(untagged)]
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Android,
    Linux,
    #[serde(other)]
    Unknown,
}

impl Platform {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Android => "android",
            Self::Linux => "linux",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnState {
    Online,
    Unstable,
    Sleeping,
    Offline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lane {
    Ui,
    Bg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Dispatched,
    Running,
    Paused,
    WaitingUser,
    Cancelling,
    Cancelled,
    Expired,
    Succeeded,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceState {
    #[serde(rename = "helper_state", default, skip_serializing_if = "String::is_empty")]
    pub helper_state: String,
    #[serde(rename = "desktop_state", default, skip_serializing_if = "String::is_empty")]
    pub desktop_state: String,
    #[serde(rename = "battery_pct", default, skip_serializing_if = "Option::is_none")]
    pub battery_pct: Option<i32>,
    #[serde(rename = "charging", default, skip_serializing_if = "Option::is_none")]
    pub charging: Option<bool>,
    #[serde(rename = "heartbeat_sec", default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_sec: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningTask {
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "state")]
    pub state: TaskState,
    #[serde(rename = "step_index")]
    pub step_index: i32,
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

/// First frame sent by Core to Server on `/api/agent/connect`.
/// Preserves exact v1 fields and adds optional 2.0 `probe_versions` and `probe_fields`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloPayload {
    #[serde(rename = "music_sources_hash", default, skip_serializing_if = "String::is_empty")]
    pub music_sources_hash: String,
    #[serde(rename = "tts_config_hash", default, skip_serializing_if = "String::is_empty")]
    pub tts_config_hash: String,
    #[serde(rename = "music_engine_ready", default, skip_serializing_if = "is_false")]
    pub music_engine_ready: bool,
    #[serde(rename = "music_verify_ready", default, skip_serializing_if = "is_false")]
    pub music_verify_ready: bool,
    #[serde(rename = "music_verify_max_script_size", default, skip_serializing_if = "is_zero_i32")]
    pub music_verify_max_script_size: i32,
    #[serde(rename = "device_id")]
    pub device_id: String,
    #[serde(rename = "token")]
    pub token: String,
    #[serde(rename = "agent_ver")]
    pub agent_version: String,
    #[serde(rename = "core_sha256", default, skip_serializing_if = "String::is_empty")]
    pub core_sha256: String,
    #[serde(rename = "platform")]
    pub platform: Platform,
    #[serde(rename = "last_ack")]
    pub last_ack: u64,
    #[serde(rename = "fresh", default, skip_serializing_if = "is_false")]
    pub fresh: bool,
    #[serde(rename = "caps_hash")]
    pub caps_hash: String,
    #[serde(rename = "running_tasks", default, deserialize_with = "crate::deserialize_null_default")]
    pub running_tasks: Vec<RunningTask>,
    #[serde(rename = "task_inventory", default, skip_serializing_if = "is_false")]
    pub task_inventory: bool,
    #[serde(rename = "desktop_operations", default, skip_serializing_if = "is_false")]
    pub desktop_operations: bool,
    #[serde(rename = "terminal_operations", default, skip_serializing_if = "is_false")]
    pub terminal_operations: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub file_operations: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub sms_operations: bool,
    /// Version 1 supports native multiplexing, scoped MCP, PTY and SFTP.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ssh_relay_v1: bool,
    #[serde(rename = "pending_task_results", default, deserialize_with = "crate::deserialize_null_default", skip_serializing_if = "Vec::is_empty")]
    pub pending_task_results: Vec<String>,
    #[serde(rename = "state", default)]
    pub state: DeviceState,
    /// 2.0 extension: supported probe protocol versions (e.g. `[1]`). Omitted by legacy Core.
    #[serde(rename = "probe_versions", default, deserialize_with = "crate::deserialize_null_default", skip_serializing_if = "Vec::is_empty")]
    pub probe_versions: Vec<u32>,
    /// 2.0 extension: supported probe capabilities (must include `"tcping_v1"` for TCPing).
    #[serde(rename = "probe_fields", default, deserialize_with = "crate::deserialize_null_default", skip_serializing_if = "Vec::is_empty")]
    pub probe_fields: Vec<String>,
    /// 2.0 extension: optional music download management capability flag.
    #[serde(rename = "music_download_manage", default, skip_serializing_if = "is_false")]
    pub music_download_manage: bool,
    /// 2.0 extension: web music jobs capability (`music_jobs_v1`, Stage 3 D07.2).
    #[serde(rename = "music_jobs_v1", default, skip_serializing_if = "is_false")]
    pub music_jobs_v1: bool,
    /// 2.0 extension: Core enforces `options.strict_quality` (never silently downgrading lossless).
    #[serde(rename = "music_strict_quality", default, skip_serializing_if = "is_false")]
    pub music_strict_quality: bool,
}

impl HelloPayload {
    /// Returns true if the peer declared probe v1 with `tcping_v1` capability.
    pub fn supports_tcping_v1(&self) -> bool {
        self.probe_versions.contains(&1) && self.probe_fields.iter().any(|f| f == "tcping_v1")
    }
}

/// Handshake reply sent by Server to Core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WelcomePayload {
    #[serde(rename = "conn_gen")]
    pub conn_gen: u64,
    #[serde(rename = "heartbeat_max_sec", default, skip_serializing_if = "is_zero_i32")]
    pub heartbeat_max_sec: i32,
    #[serde(rename = "heartbeat_sec")]
    pub heartbeat_sec: i32,
    #[serde(rename = "server_time")]
    pub server_time: i64,
    #[serde(rename = "last_ack")]
    pub last_ack: u64,
    #[serde(rename = "need_caps")]
    pub need_caps: bool,
    #[serde(rename = "token_rotate", default, skip_serializing_if = "String::is_empty")]
    pub token_rotate: String,
    #[serde(rename = "active_task_heartbeat", default, skip_serializing_if = "is_false")]
    pub active_task_heartbeat: bool,
    #[serde(rename = "task_heartbeat", default, skip_serializing_if = "is_false")]
    pub task_heartbeat: bool,
    #[serde(rename = "core_update_id", default, skip_serializing_if = "String::is_empty")]
    pub core_update_id: String,
    #[serde(rename = "desktop_policy", default, skip_serializing_if = "Option::is_none")]
    pub desktop_policy: Option<DesktopPolicy>,
    /// 2.0 extension: negotiated probe protocol version (1). Omitted when disabled or unsupported.
    #[serde(rename = "probe_version", default, skip_serializing_if = "Option::is_none")]
    pub probe_version: Option<u32>,
    /// 2.0 extension: accepted web music jobs capability (`music_jobs_v1`).
    #[serde(rename = "music_jobs_v1", default, skip_serializing_if = "is_false")]
    pub music_jobs_v1: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capability {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "version")]
    pub version: i32,
    #[serde(rename = "lane")]
    pub lane: Lane,
    #[serde(rename = "disabled_by_default", default, skip_serializing_if = "is_false")]
    pub disabled_by_default: bool,
    #[serde(rename = "params_schema")]
    pub params_schema: Box<RawValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapsReportPayload {
    #[serde(rename = "capabilities", default, deserialize_with = "crate::deserialize_null_default")]
    pub capabilities: Vec<Capability>,
    #[serde(rename = "flows_cached", default, deserialize_with = "crate::deserialize_null_default")]
    pub flows_cached: Vec<String>,
    #[serde(rename = "tools", default, deserialize_with = "crate::deserialize_null_default", skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<MCPTool>,
    #[serde(rename = "resources", default, deserialize_with = "crate::deserialize_null_default", skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<MCPResource>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CapabilitiesReport {
    #[serde(flatten)]
    pub report: CapsReportPayload,
    #[serde(rename = "hash")]
    pub hash: String,
}

// A flattened derive buffers nested JSON as Serde Content, losing the raw
// schema fragments expected by Capability and MCPTool. Decode directly.
impl<'de> Deserialize<'de> for CapabilitiesReport {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            hash: String,
            #[serde(default, deserialize_with = "crate::deserialize_null_default")]
            capabilities: Vec<Capability>,
            #[serde(default, deserialize_with = "crate::deserialize_null_default")]
            flows_cached: Vec<String>,
            #[serde(default, deserialize_with = "crate::deserialize_null_default")]
            tools: Vec<MCPTool>,
            #[serde(default, deserialize_with = "crate::deserialize_null_default")]
            resources: Vec<MCPResource>,
        }
        let fields = Fields::deserialize(deserializer)?;
        Ok(Self {
            hash: fields.hash,
            report: CapsReportPayload {
                capabilities: fields.capabilities,
                flows_cached: fields.flows_cached,
                tools: fields.tools,
                resources: fields.resources,
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRef {
    #[serde(rename = "task_id")]
    pub task_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAssignment {
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "capability")]
    pub capability: String,
    #[serde(rename = "lane")]
    pub lane: Lane,
    #[serde(rename = "expires_at")]
    pub expires_at: i64,
    #[serde(rename = "title", default, skip_serializing_if = "String::is_empty")]
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskControl {
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "force", default, skip_serializing_if = "is_false")]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStatus {
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "state")]
    pub state: TaskState,
    #[serde(rename = "step_index")]
    pub step_index: i32,
    #[serde(rename = "heartbeat_only", default, skip_serializing_if = "is_false")]
    pub heartbeat_only: bool,
    /// Only an active tool may renew its own wait. Older agents omit both fields.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub call_id: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub returning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskProgressPayload {
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "step_index")]
    pub step_index: i32,
    #[serde(rename = "step_total")]
    pub step_total: i32,
    #[serde(rename = "step_key")]
    pub step_key: String,
    #[serde(rename = "step_name")]
    pub step_name: String,
    #[serde(rename = "status")]
    pub status: String,
    #[serde(rename = "attempt")]
    pub attempt: i32,
    #[serde(rename = "elapsed_ms")]
    pub elapsed_ms: i64,
    #[serde(rename = "detail")]
    pub detail: String,
    #[serde(rename = "attachment_id")]
    pub attachment_id: Option<String>,
    #[serde(rename = "timeout_ms", default, skip_serializing_if = "is_zero_i64")]
    pub timeout_ms: i64,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskResultPayload {
    #[serde(rename = "task_id")]
    pub task_id: String,
    #[serde(rename = "state")]
    pub state: TaskState,
    #[serde(rename = "result", default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Box<RawValue>>,
    #[serde(rename = "error_code", default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<ErrorCode>,
    /// Optional first-class attachment reference for media-producing tasks.
    /// The result JSON still carries the detailed upload metadata for old peers.
    #[serde(rename = "attachment_id", default, skip_serializing_if = "String::is_empty")]
    pub attachment_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Enrollment {
    #[serde(rename = "key")]
    pub key: String,
    #[serde(rename = "machine_id")]
    pub machine_id: String,
    #[serde(rename = "token")]
    pub token: String,
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "group", default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(rename = "platform")]
    pub platform: Platform,
    #[serde(rename = "arch")]
    pub arch: String,
    #[serde(rename = "os_version")]
    pub os_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentResult {
    #[serde(rename = "device_id")]
    pub device_id: String,
    #[serde(rename = "update_key")]
    pub update_key: String,
}

// Legacy caps_hash constants — MUST NOT be modified or suffixed arbitrarily (Stage 1 §4.1).
pub const ANDROID_UNINSTALL_CAPS_HASH: &str = "m7-tasks-v1-android-uninstall";
pub const ANDROID_UPDATE_CAPS_HASH: &str = "m7-tasks-v1-android-uninstall-update";
pub const WINDOWS_UNINSTALL_CAPS_HASH: &str = "m5-tasks-v2-windows-browser-uninstall";
pub const PREVIOUS_WINDOWS_UNINSTALL_CAPS_HASH: &str = "m45-tasks-v2-windows-uninstall";
pub const LEGACY_WINDOWS_UNINSTALL_CAPS_HASH: &str = "m4-tasks-v1-windows-uninstall";
pub const LINUX_UNINSTALL_CAPS_HASH: &str = "m5-tasks-v2-linux-uninstall";
pub const WINDOWS_UPDATE_CAPS_HASH: &str = "m5-tasks-v2-windows-browser-uninstall-update";
pub const LINUX_UPDATE_CAPS_HASH: &str = "m5-tasks-v2-linux-uninstall-update";

pub fn task_capabilities_hash(platform: &Platform) -> String {
    match platform {
        Platform::Windows => "m5-tasks-v2-windows-browser".to_owned(),
        Platform::Linux => "m5-tasks-v2-linux".to_owned(),
        Platform::Android => "m7-tasks-v1-android".to_owned(),
        Platform::Unknown => "m4-tasks-v1-unknown".to_owned(),
    }
}

pub fn supports_core_update(platform: &Platform, hash: &str) -> bool {
    matches!(
        (platform, hash),
        (Platform::Windows, WINDOWS_UPDATE_CAPS_HASH)
            | (Platform::Linux, LINUX_UPDATE_CAPS_HASH)
            | (Platform::Android, ANDROID_UPDATE_CAPS_HASH)
    )
}

pub fn supports_uninstall(hash: &str) -> bool {
    matches!(
        hash,
        ANDROID_UNINSTALL_CAPS_HASH
            | ANDROID_UPDATE_CAPS_HASH
            | WINDOWS_UNINSTALL_CAPS_HASH
            | PREVIOUS_WINDOWS_UNINSTALL_CAPS_HASH
            | "m45-tasks-v1-windows-uninstall"
            | LEGACY_WINDOWS_UNINSTALL_CAPS_HASH
            | LINUX_UNINSTALL_CAPS_HASH
            | WINDOWS_UPDATE_CAPS_HASH
            | LINUX_UPDATE_CAPS_HASH
    )
}

pub fn supports_brain(platform: &Platform, hash: &str) -> bool {
    match platform {
        Platform::Windows => {
            hash == task_capabilities_hash(platform)
                || hash == "m45-tasks-v2-windows"
                || hash == "m45-tasks-v1-windows"
                || hash == "m4-tasks-v1-windows"
                || (supports_uninstall(hash)
                    && hash != ANDROID_UNINSTALL_CAPS_HASH
                    && hash != ANDROID_UPDATE_CAPS_HASH)
        }
        Platform::Android => {
            hash == task_capabilities_hash(platform)
                || hash == ANDROID_UNINSTALL_CAPS_HASH
                || hash == ANDROID_UPDATE_CAPS_HASH
        }
        Platform::Linux => {
            hash == task_capabilities_hash(platform)
                || hash == LINUX_UNINSTALL_CAPS_HASH
                || hash == LINUX_UPDATE_CAPS_HASH
        }
        Platform::Unknown => false,
    }
}

pub fn supports_tasks(platform: &Platform, hash: &str) -> bool {
    hash == task_capabilities_hash(platform)
        || supports_brain(platform, hash)
        || hash == format!("m3-tasks-v1-{}", platform.as_str())
}

const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Generate a 26-character Crockford Base32 ULID matching `proto.NewID`.
pub fn new_id() -> String {
    let mut b = [0u8; 16];
    let mut ts = now_unix_ms() as u64;
    for i in (0..6).rev() {
        b[i] = (ts & 0xff) as u8;
        ts >>= 8;
    }
    rand::thread_rng().fill_bytes(&mut b[6..]);
    encode_ulid_bytes(b)
}

pub fn encode_ulid_bytes(b: [u8; 16]) -> String {
    let mut value = u128::from_be_bytes(b);
    let mut out = [0u8; 26];
    for slot in out.iter_mut().rev() {
        *slot = CROCKFORD_ALPHABET[(value & 31) as usize];
        value >>= 5;
    }
    String::from_utf8(out.to_vec()).expect("Crockford alphabet is ASCII")
}

pub fn is_valid_ulid(id: &str) -> bool {
    id.len() == 26 && id.bytes().all(|c| CROCKFORD_ALPHABET.contains(&c))
}

/// Generate a 32-byte URL-safe base64 device token matching `proto.NewToken`.
pub fn new_token() -> String {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

/// Validate a 32-byte raw URL-safe base64 token and return its SHA-256 hex digest matching `proto.TokenHash`.
pub fn token_hash(token: &str) -> Result<String, ProtocolError> {
    let raw = URL_SAFE_NO_PAD
        .decode(token)
        .map_err(|_| ProtocolError::InvalidToken)?;
    if raw.len() != 32 || URL_SAFE_NO_PAD.encode(&raw) != token {
        return Err(ProtocolError::InvalidToken);
    }
    Ok(crate::sha256_hex(&raw))
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulid_and_token_hash_match_go_semantics() {
        let id = new_id();
        assert_eq!(id.len(), 26);
        assert!(is_valid_ulid(&id));

        let token = new_token();
        let hash = token_hash(&token).expect("valid token");
        assert_eq!(hash.len(), 64);

        // Non-canonical or wrong-length token must be rejected
        assert!(token_hash("short").is_err());
        assert!(token_hash(&format!("{token}=")).is_err());
    }

    #[test]
    fn legacy_caps_hash_rules_preserved() {
        assert!(supports_core_update(&Platform::Windows, WINDOWS_UPDATE_CAPS_HASH));
        assert!(!supports_core_update(&Platform::Windows, LINUX_UPDATE_CAPS_HASH));
        assert!(supports_brain(&Platform::Android, ANDROID_UNINSTALL_CAPS_HASH));
        assert!(!supports_brain(&Platform::Windows, ANDROID_UNINSTALL_CAPS_HASH));
        assert!(supports_tasks(&Platform::Linux, "m3-tasks-v1-linux"));
    }

    #[test]
    fn hello_omits_probe_fields_when_empty_and_accepts_unknown_fields() {
        let legacy_json = r#"{
            "device_id":"dev_1",
            "token":"tok_1",
            "agent_ver":"1.0.0",
            "platform":"linux",
            "last_ack":5,
            "caps_hash":"m5-tasks-v2-linux-uninstall-update",
            "running_tasks":[],
            "state":{},
            "future_unknown_flag":true
        }"#;
        let parsed: HelloPayload = serde_json::from_str(legacy_json).expect("parse legacy hello");
        assert!(!parsed.supports_tcping_v1());
        let reencoded = serde_json::to_string(&parsed).expect("serialize hello");
        assert!(!reencoded.contains("probe_versions"));
        assert!(!reencoded.contains("probe_fields"));
    }
}
