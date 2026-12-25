//! Resource & time ceilings enforced on untrusted LX music source scripts.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsExecutionLimits {
    pub max_script_bytes: usize,
    pub init_timeout_ms: u64,
    pub call_timeout_ms: u64,
    pub http_request_timeout_ms: u64,
    pub max_http_response_bytes: usize,
    pub max_timers: usize,
    pub max_memory_bytes: usize,
}

impl Default for JsExecutionLimits {
    fn default() -> Self {
        Self {
            max_script_bytes: gh_protocol::MAX_MUSIC_SCRIPT,
            init_timeout_ms: 10_000,
            call_timeout_ms: 15_000,
            http_request_timeout_ms: 15_000,
            max_http_response_bytes: 2 << 20,
            max_timers: 64,
            max_memory_bytes: 32 << 20,
        }
    }
}
