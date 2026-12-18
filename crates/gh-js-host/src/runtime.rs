//! Trait boundary for interchangeable JS runtimes (QuickJS / Boa / external worker).

use std::collections::BTreeMap;

use gh_protocol::MusicPlatformCaps;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::limits::JsExecutionLimits;

#[derive(Debug, Error)]
pub enum JsHostError {
    #[error("script exceeds maximum size ({actual} > {limit} bytes)")]
    ScriptTooLarge { actual: usize, limit: usize },
    #[error("script execution timed out or interrupted")]
    Interrupted,
    #[error("js runtime error: {0}")]
    Runtime(String),
    #[error("js engine backend not compiled in this baseline build")]
    BackendNotConfigured,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LxInitReport {
    pub init_ms: i64,
    pub sources: BTreeMap<String, MusicPlatformCaps>,
    pub console: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LxUrlRequest {
    pub platform: String,
    pub action: String,
    pub quality: String,
    pub music_info: serde_json::Value,
}

/// Core runtime contract implemented by QuickJS (or replacement engine) in Stage 4.
pub trait JsHostEngine: Send + Sync {
    fn engine_name(&self) -> &'static str;
    fn init_source(&self, script: &str, limits: &JsExecutionLimits) -> Result<LxInitReport, JsHostError>;
    fn invoke_request(
        &self,
        source_id: &str,
        req: &LxUrlRequest,
        limits: &JsExecutionLimits,
    ) -> Result<serde_json::Value, JsHostError>;
    fn interrupt_all(&self);
}
