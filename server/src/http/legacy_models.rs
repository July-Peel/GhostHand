//! 兼容旧版 v1 路由所需的请求与响应数据模型定义（严格与处理方法文件分离）。

use serde::{Deserialize, Serialize};

/// 获取上游 LLM 可用模型列表的请求体。
#[derive(Debug, Clone, Deserialize)]
pub struct FetchLlmModelsRequest {
    pub base_url: String,
    pub api_key: String,
}

/// 更新已存在 SSH 设备凭据与中转配置的请求体。
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateSshConfigRequest {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_kind: String,
    #[serde(default)]
    pub secret: String,
    #[serde(default)]
    pub host_agent_id: String,
}

/// 更新设备 RDP 凭据与解锁策略的请求体。
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateRdpConfigRequest {
    pub username: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub password: String,
    #[serde(default = "default_rdp_port")]
    pub rdp_port: u16,
    #[serde(default = "default_true")]
    pub auto_unlock: bool,
    #[serde(default = "default_true")]
    pub auto_relock: bool,
    #[serde(default)]
    pub keep_system_awake: bool,
}

/// 返回默认 RDP 端口 3389。
fn default_rdp_port() -> u16 {
    3389
}

/// 返回布尔默认值 true。
fn default_true() -> bool {
    true
}

/// 设备 RDP 状态响应模型。
#[derive(Debug, Clone, Serialize)]
pub struct DeviceRdpStatusResponse {
    pub configured: bool,
    pub username: String,
    pub domain: String,
    pub rdp_port: u16,
    pub auto_unlock: bool,
    pub auto_relock: bool,
    pub keep_system_awake: bool,
    pub auth_fail_count: i64,
    pub suspended: bool,
    pub last_result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preflight: Option<serde_json::Value>,
}

/// 更新音源元信息或脚本内容的请求体。
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateMusicSourceRequest {
    pub auto_verify:Option<bool>,
    #[serde(default)] pub refetch_url:bool,
    #[serde(default)] pub verify_device_id:String,
    pub name: Option<String>,
    pub priority: Option<i32>,
    pub enabled: Option<bool>,
    pub script: Option<String>,
}

/// 将指定音源集合推送到目标设备的请求体。
#[derive(Debug, Clone, Deserialize)]
pub struct PushMusicSourcesRequest {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub all_devices: bool,
    #[serde(default)]
    pub device_ids: Vec<String>,
    #[serde(default)]
    pub source_ids: Vec<String>,
    #[serde(default)]
    pub sync_offline: Option<bool>,
    #[serde(default)]
    pub force: bool,
}

/// 设备级音源绑定与同步状态摘要模型。
#[derive(Debug, Clone, Serialize)]
pub struct MusicDeviceSyncSummary {
    pub verify_ready:bool,
    pub device_id: String,
    pub device_name: String,
    pub name: String,
    pub platform: String,
    pub conn_state: String,
    pub sync_state: String,
    pub desired_bundle_hash: String,
    pub applied_bundle_hash: String,
    pub detail: String,
    pub last_sync_detail: String,
    pub operation_id: String,
    pub applied_at: Option<i64>,
    pub desired_sources: Vec<serde_json::Value>,
    pub loaded_sources: serde_json::Value,
    pub source_ids: Vec<String>,
}

/// TTS 试听或节点合成请求体。
#[derive(Debug, Clone, Deserialize)]
pub struct TtsSynthesizeRequest {
    #[serde(default)]
    pub device_id: String,
    #[serde(default, alias="Style")]
    pub style: String,
    #[serde(default, alias="Text")]
    pub text: String,
    #[serde(default, alias="Voice")]
    pub voice: String,
    #[serde(default, alias="Rate")]
    pub rate: String,
    #[serde(default, alias="Pitch")]
    pub pitch: String,
}

/// 配对安装包单文件描述模型。
#[derive(Debug, Clone, Serialize)]
pub struct PairingFileEntry {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub present: bool,
}

/// 节点拉取单个音源脚本时的签名查询参数模型（对齐 Go `fetchMusicScript`）。
#[derive(Debug, Clone, Deserialize)]
pub struct MusicScriptFetchQuery {
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub operation: String,
    #[serde(default)]
    pub nonce: String,
    #[serde(default)]
    pub expires: String,
    #[serde(default)]
    pub signature: String,
}
