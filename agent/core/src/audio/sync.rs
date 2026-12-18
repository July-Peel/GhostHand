//! Music source sync & verification persistence compatible with Go `runtime/audio/music_sources.json`
//! and `tts_config.json` (Stage 4 M01).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gh_js_host::{JsExecutionLimits, JsHostEngine};
use gh_music::MusicSourceRegistry;
use gh_protocol::{
    MusicSourceSyncPayload, MusicSourceSyncResultPayload, MusicSourceVerifyPayload,
    MusicSourceVerifyReply, TtsConfigSyncPayload, TtsSyncResult, MAX_MUSIC_VERIFY_REPORT,
};
use gh_tts::validate_tts_config;
use serde_json::json;

pub struct AudioConfigStore {
    root: PathBuf,
}

impl AudioConfigStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn sources_json_path(&self) -> PathBuf {
        self.root.join("music_sources.json")
    }

    pub fn tts_json_path(&self) -> PathBuf {
        self.root.join("tts_config.json")
    }

    pub fn jobs_db_path(&self) -> PathBuf {
        self.root.join("audio-jobs.db")
    }

    pub fn load_persisted_sources(
        &self,
        registry: &MusicSourceRegistry,
        limits: &JsExecutionLimits,
    ) -> Option<MusicSourceSyncResultPayload> {
        let raw = fs::read(self.sources_json_path()).ok()?;
        let payload: MusicSourceSyncPayload = serde_json::from_slice(&raw).ok()?;
        Some(registry.apply_sync_bundle(&payload, limits))
    }

    pub fn handle_source_sync(
        &self,
        registry: &MusicSourceRegistry,
        payload: &MusicSourceSyncPayload,
        limits: &JsExecutionLimits,
    ) -> MusicSourceSyncResultPayload {
        let mut result = registry.apply_sync_bundle(payload, limits);
        if result.state == "synced" || result.state == "partial" {
            if let Err(err) = self.persist_json(&self.sources_json_path(), payload) {
                tracing::warn!(error = %err, "failed to persist music_sources.json");
                result.detail = format!("{}; persist warning: {err}", result.detail);
            }
        }
        result
    }

    fn persist_json<T: serde::Serialize>(&self, dest: &Path, val: &T) -> Result<(), std::io::Error> {
        fs::create_dir_all(&self.root)?;
        let bytes = serde_json::to_vec_pretty(val)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = dest.with_extension("json.tmp");
        fs::write(&tmp, &bytes)?;
        fs::rename(&tmp, dest)?;
        Ok(())
    }

    pub fn handle_source_verify(
        &self,
        registry: &MusicSourceRegistry,
        payload: &MusicSourceVerifyPayload,
        limits: &JsExecutionLimits,
    ) -> MusicSourceVerifyReply {
        let host = registry.js_host();
        match host.init_source(&payload.script, limits) {
            Ok(report) => {
                let mut report_val = json!({
                    "init_ms": report.init_ms,
                    "metadata": report.metadata,
                    "sources": report.sources,
                    "check_lossless": payload.check_lossless,
                });
                let serialized = serde_json::to_string(&report_val).unwrap_or_default();
                if serialized.len() > MAX_MUSIC_VERIFY_REPORT {
                    report_val = json!({
                        "init_ms": report.init_ms,
                        "truncated": true,
                        "sources": report.sources,
                    });
                }
                let raw = serde_json::value::to_raw_value(&report_val).ok();
                MusicSourceVerifyReply {
                    id: payload.id.clone(),
                    report: raw,
                    error: String::new(),
                }
            }
            Err(err) => MusicSourceVerifyReply {
                id: payload.id.clone(),
                report: None,
                error: err.to_string(),
            },
        }
    }

    pub fn load_tts_config(&self) -> Option<TtsConfigSyncPayload> {
        let raw = fs::read(self.tts_json_path()).ok()?;
        serde_json::from_slice(&raw).ok()
    }

    pub fn handle_tts_sync(&self, cfg: &TtsConfigSyncPayload) -> TtsSyncResult {
        if let Err(err) = validate_tts_config(cfg) {
            return TtsSyncResult {
                config_sha256: cfg.config_sha256.clone(),
                error: err.to_string(),
            };
        }
        let expected = cfg.compute_hash();
        let _ = fs::create_dir_all(&self.root);
        if let Ok(bytes) = serde_json::to_vec_pretty(cfg) {
            let tmp = self.root.join(".tts_config.json.tmp");
            if fs::write(&tmp, &bytes).is_ok() {
                let _ = fs::rename(&tmp, self.tts_json_path());
            }
        }
        TtsSyncResult {
            config_sha256: expected,
            error: String::new(),
        }
    }
}

pub fn create_registry_and_hydrate(root: PathBuf) -> (Arc<MusicSourceRegistry>, AudioConfigStore) {
    let store = AudioConfigStore::new(root);
    let registry = Arc::new(MusicSourceRegistry::new());
    let _ = store.load_persisted_sources(&registry, &JsExecutionLimits::default());
    (registry, store)
}
