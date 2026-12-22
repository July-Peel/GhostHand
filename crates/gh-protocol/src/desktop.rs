//! Desktop RDP and Chrome extension status wire types matching `proto/desktop.go`.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::wire::{ErrorCode, MessageType};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPolicy {
    #[serde(rename = "keep_system_awake")]
    pub keep_system_awake: bool,
}

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopRequest {
    #[serde(rename = "operation_id")]
    pub operation_id: String,
    #[serde(rename = "ticket", default, skip_serializing_if = "String::is_empty")]
    pub ticket: String,
    #[serde(rename = "port", default, skip_serializing_if = "is_zero_i32")]
    pub port: i32,
    #[serde(rename = "session_id", default, skip_serializing_if = "is_zero_u32")]
    pub session_id: u32,
    #[serde(rename = "expires_at")]
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopResult {
    #[serde(rename = "operation_id")]
    pub operation_id: String,
    #[serde(rename = "kind")]
    pub kind: MessageType,
    #[serde(rename = "ok")]
    pub ok: bool,
    #[serde(rename = "stage", default, skip_serializing_if = "String::is_empty")]
    pub stage: String,
    #[serde(rename = "code", default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ErrorCode>,
    #[serde(rename = "detail", default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Box<RawValue>>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserExtensionStatus {
    #[serde(rename = "browser")]
    pub browser: String,
    #[serde(rename = "extension_id")]
    pub extension_id: String,
    #[serde(rename = "version")]
    pub version: String,
    #[serde(rename = "connected")]
    pub connected: bool,
    #[serde(rename = "installed")]
    pub installed: bool,
    #[serde(rename = "registered")]
    pub registered: bool,
    #[serde(rename = "bundle_present")]
    pub bundle_present: bool,
    #[serde(rename = "already_installed", default, skip_serializing_if = "is_false")]
    pub already_installed: bool,
    #[serde(rename = "already_uninstalled", default, skip_serializing_if = "is_false")]
    pub already_uninstalled: bool,
    #[serde(rename = "error", default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Legacy senders omit the selector and query Chrome.
#[derive(Serialize,Deserialize)]
pub struct BrowserStatusRequest {
    #[serde(flatten)]
    pub request: DesktopRequest,
    #[serde(default,skip_serializing_if="String::is_empty")]
    pub browser:String,
}

impl BrowserExtensionStatus {
    pub fn valid_for(&self,browser:&str)->bool{
        matches!(browser,"chrome"|"edge") && self.browser==browser && self.error.is_empty()
            && self.version.len()<=64 && self.version.bytes().all(|b|b.is_ascii_digit()||b==b'.')
            && (self.extension_id.is_empty() || (self.extension_id.len()==32 && self.extension_id.bytes().all(|b|matches!(b,b'a'..=b'p'))))
    }
}
