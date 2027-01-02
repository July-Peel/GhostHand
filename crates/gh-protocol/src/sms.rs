//! Android-only interactive SMS viewing and read-state protocol types.
//!
//! Deliberately isolated from MCP and outbox replay: requests are real-time,
//! read-only against the SMS content store (except toggling read/unread state),
//! and never send SMS messages.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

pub const SMS_DEFAULT_LIMIT: u32 = 50;
pub const SMS_MAX_LIMIT: u32 = 200;
pub const SMS_MAX_OFFSET: u32 = 100_000;
pub const SMS_MAX_MARK_IDS: usize = 100;
pub const SMS_MAX_QUERY_CHARS: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SmsRequest {
    List {
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        limit: u32,
        #[serde(default)]
        unread_only: bool,
        #[serde(default)]
        query: String,
    },
    SetRead {
        ids: Vec<i64>,
        read: bool,
    },
}

impl SmsRequest {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::List {
                offset,
                limit,
                query,
                ..
            } => {
                if *offset > SMS_MAX_OFFSET {
                    return Err("分页偏移量超出上限。");
                }
                if *limit > SMS_MAX_LIMIT {
                    return Err("单页条数超出上限。");
                }
                if query.contains('\0') || query.chars().count() > SMS_MAX_QUERY_CHARS {
                    return Err("搜索关键词过长或包含非法字符。");
                }
                Ok(())
            }
            Self::SetRead { ids, .. } => {
                if ids.is_empty() {
                    return Err("请至少选择一条短信。");
                }
                if ids.len() > SMS_MAX_MARK_IDS {
                    return Err("单次最多同时标记 100 条短信。");
                }
                if ids.iter().any(|&id| id <= 0) {
                    return Err("短信标识无效。");
                }
                Ok(())
            }
        }
    }
}

/// Wire request envelope sent from Server to Android Agent Core (`seq = 0`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmsCall {
    pub id: String,
    pub request: SmsRequest,
}

/// Wire reply envelope sent from Android Agent Core back to Server (`seq = 0`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmsResultPayload {
    pub call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Box<RawValue>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// One SMS record from Android's `sms` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SmsMessage {
    pub id: i64,
    pub thread_id: i64,
    pub address: String,
    pub body: String,
    /// Unix timestamp in milliseconds.
    pub date: i64,
    /// Android `Telephony.Sms.TYPE_*` (1=inbox, 2=sent, 3=draft, 4=outbox, 5=failed, 6=queued).
    pub msg_type: i32,
    pub read: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_id: Option<i64>,
}

/// Response payload for `SmsRequest::List`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SmsListResponse {
    pub messages: Vec<SmsMessage>,
    pub total: u64,
    pub unread_total: u64,
    pub offset: u32,
    pub limit: u32,
    pub has_more: bool,
}

/// Response payload for `SmsRequest::SetRead`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SmsSetReadResponse {
    pub updated: usize,
    pub read: bool,
    pub ids: Vec<i64>,
}
