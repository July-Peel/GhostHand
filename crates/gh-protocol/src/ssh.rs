//! SSH relay wire payloads matching `proto/ssh.go`.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::wire::ConnState;

pub const SSH_AUTH_PASSWORD: &str = "password";
pub const SSH_AUTH_PRIVATE_KEY: &str = "private_key";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshConnectPayload {
    #[serde(rename = "ssh_device_id")]
    pub ssh_device_id: String,
    #[serde(rename = "attempt_id", default, skip_serializing_if = "String::is_empty")]
    pub attempt_id: String,
    #[serde(rename = "host")]
    pub host: String,
    #[serde(rename = "port")]
    pub port: u16,
    #[serde(rename = "username")]
    pub username: String,
    #[serde(rename = "auth_kind")]
    pub auth_kind: String,
    #[serde(rename = "secret")]
    pub secret: String,
    #[serde(rename = "host_key_fp", default, skip_serializing_if = "String::is_empty")]
    pub host_key_fp: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshDisconnectPayload {
    #[serde(rename = "ssh_device_id")]
    pub ssh_device_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshStatePayload {
    #[serde(rename = "ssh_device_id")]
    pub ssh_device_id: String,
    #[serde(rename = "attempt_id", default, skip_serializing_if = "String::is_empty")]
    pub attempt_id: String,
    #[serde(rename = "state")]
    pub state: ConnState,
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
    #[serde(rename = "tool_name")]
    pub tool_name: String,
    #[serde(rename = "arguments")]
    pub arguments: Box<RawValue>,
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
    #[serde(rename = "data", default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Box<RawValue>>,
    #[serde(rename = "error", default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}
