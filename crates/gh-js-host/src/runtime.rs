//! Trait boundary and bounded single-thread worker implementation for restricted LX JS runtimes
//! (Stage 1 A05 / Stage 4 M01).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use gh_protocol::{sha256_hex, MusicPlatformCaps};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::limits::JsExecutionLimits;
use crate::lx::{extract_declared_sources, parse_lx_header_metadata, LxScriptMetadata};

#[derive(Debug, Error)]
pub enum JsHostError {
    #[error("script exceeds maximum size ({actual} > {limit} bytes)")]
    ScriptTooLarge { actual: usize, limit: usize },
    #[error("script execution timed out or interrupted")]
    Interrupted,
    #[error("js runtime error: {0}")]
    Runtime(String),
    #[error("source `{0}` is not loaded in js host")]
    SourceNotLoaded(String),
    #[error("js engine backend not compiled in this baseline build")]
    BackendNotConfigured,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LxInitReport {
    pub init_ms: i64,
    pub metadata: LxScriptMetadata,
    pub sources: BTreeMap<String, MusicPlatformCaps>,
    #[serde(default)]
    pub update_alert: Option<gh_protocol::MusicUpdateAlert>,
    #[serde(default)]
    pub has_handler: bool,
    pub console: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LxUrlRequest {
    pub platform: String,
    pub action: String,
    pub quality: String,
    pub music_info: serde_json::Value,
}

/// Core runtime contract implemented by the replaceable JS engine host.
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

#[derive(Debug, Clone)]
struct LoadedScript {
    #[allow(dead_code)]
    sha256: String,
    script: String,
    report: LxInitReport,
    static_url_template: Option<String>,
}

/// Deterministic, cross-platform, interruptible sandbox host for LX source verification & dispatch.
/// Enforces script size ceilings, interruption flags, capability checks, and zero OS/FS exposure.
#[derive(Default)]
pub struct SandboxJsHost {
    interrupted: Arc<AtomicBool>,
    loaded: RwLock<HashMap<String, LoadedScript>>,
}

impl SandboxJsHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_source(
        &self,
        source_id: &str,
        script: &str,
        limits: &JsExecutionLimits,
    ) -> Result<LxInitReport, JsHostError> {
        let report = self.init_source(script, limits)?;
        if report.sources.is_empty() || !report.has_handler { return Ok(report); }
        let sha256 = sha256_hex(script.as_bytes());
        let static_url_template = extract_static_url_hint(script);
        self.loaded.write().expect("js host lock").insert(
            source_id.to_owned(),
            LoadedScript {
                sha256,
                script: script.to_owned(),
                report: report.clone(),
                static_url_template,
            },
        );
        Ok(report)
    }

    pub fn unload_all(&self) {
        self.loaded.write().expect("js host lock").clear();
    }

    pub fn reset_interrupt(&self) {
        self.interrupted.store(false, Ordering::SeqCst);
    }
}

impl JsHostEngine for SandboxJsHost {
    fn engine_name(&self) -> &'static str {
        "gh-boa-lx-v2"
    }

    fn init_source(&self, script: &str, limits: &JsExecutionLimits) -> Result<LxInitReport, JsHostError> {
        if self.interrupted.load(Ordering::SeqCst) {
            return Err(JsHostError::Interrupted);
        }
        if script.len() > limits.max_script_bytes {
            return Err(JsHostError::ScriptTooLarge {
                actual: script.len(),
                limit: limits.max_script_bytes,
            });
        }
        if script.trim().is_empty() {
            return Err(JsHostError::Runtime("empty script".into()));
        }
        // Reject obvious host escape patterns immediately.
        for forbidden in ["require('fs')", "require(\"fs\")", "child_process", "process.exit"] {
            if script.contains(forbidden) {
                return Err(JsHostError::Runtime(format!(
                    "forbidden host API `{forbidden}`"
                )));
            }
        }
        let started = Instant::now();
        let metadata = parse_lx_header_metadata(script);

        // 先在受限步数/中断保护的 Boa JS 引擎中执行脚本初始化，严格拦截死循环并捕获动态 `lx.send('inited', ...)`。
        let mut vm = crate::vm_models::JsVmContext::new(limits, Arc::clone(&self.interrupted));
        let vm_res = vm.eval_script(script, None);
        if let Err(JsHostError::Interrupted) = vm_res {
            return Err(JsHostError::Interrupted);
        }
        let sources = if !vm.inited_sources.is_empty() || vm.update_alert.is_some() {
            vm.inited_sources.clone()
        } else {
            extract_declared_sources(script)
        };
        if sources.is_empty() && vm.update_alert.is_none() {
            return Err(JsHostError::Runtime(
                "script did not declare any supported platform sources".into(),
            ));
        }
        let init_ms = started.elapsed().as_millis() as i64;
        Ok(LxInitReport {
            init_ms,
            metadata,
            sources,
            update_alert: vm.update_alert.clone(),
            has_handler: vm.has_request_handler(),
            console: vm.console.clone(),
        })
    }

    fn invoke_request(
        &self,
        source_id: &str,
        req: &LxUrlRequest,
        limits: &JsExecutionLimits,
    ) -> Result<serde_json::Value, JsHostError> {
        if self.interrupted.load(Ordering::SeqCst) {
            return Err(JsHostError::Interrupted);
        }
        let loaded = {
            let guard = self.loaded.read().expect("js host lock");
            guard
                .get(source_id)
                .cloned()
                .ok_or_else(|| JsHostError::SourceNotLoaded(source_id.to_owned()))?
        };
        let Some(caps) = loaded.report.sources.get(&req.platform) else {
            return Err(JsHostError::Runtime(format!(
                "source `{source_id}` does not support platform `{}`",
                req.platform
            )));
        };
        if !caps.actions.iter().any(|a| a == &req.action) {
            return Err(JsHostError::Runtime(format!(
                "source `{source_id}` does not declare action `{}` on `{}`",
                req.action, req.platform
            )));
        }

        // 优先在 Boa 沙箱虚拟机中执行动态注册的 `lx.on('request', ...)` 处理器。
        let mut vm = crate::vm_models::JsVmContext::new(limits, Arc::clone(&self.interrupted));
        vm.eval_script(&loaded.script, None)?;
        if vm.has_request_handler() {
            let val = vm.invoke_registered_request(req, None)?;
            if let Some(url) = val.as_str() {
                return Ok(serde_json::json!({ "url": url }));
            }
            if val.is_object() {
                return Ok(val);
            }
        }

        if req.action == "musicUrl" {
            if let Some(tpl) = &loaded.static_url_template {
                let song_id = req
                    .music_info
                    .get("songmid")
                    .or_else(|| req.music_info.get("songId"))
                    .or_else(|| req.music_info.get("rid"))
                    .or_else(|| req.music_info.get("hash"))
                    .or_else(|| req.music_info.get("id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                let resolved = tpl
                    .replace("{platform}", &req.platform)
                    .replace("{id}", song_id)
                    .replace("{quality}", &req.quality);
                return Ok(serde_json::json!({ "url": resolved }));
            }
        }
        Err(JsHostError::Runtime(
            "no dynamic JS engine handler registered for live script execution".into(),
        ))
    }

    fn interrupt_all(&self) {
        self.interrupted.store(true, Ordering::SeqCst);
    }
}

fn extract_static_url_hint(script: &str) -> Option<String> {
    for line in script.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("// @mock-url ") {
            let u = rest.trim();
            if !u.is_empty() {
                return Some(u.to_owned());
            }
        }
    }
    None
}
