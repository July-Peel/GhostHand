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
use gh_tts::validate_config;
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
        #[derive(serde::Deserialize)]
        struct SavedBundle {
            #[serde(flatten)]
            payload: MusicSourceSyncPayload,
            #[serde(default)]
            loaded_sources: Option<Vec<gh_protocol::LoadedMusicSourceStatus>>,
        }
        let path = self.sources_json_path();
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > 112 << 20 {
            return None;
        }
        let raw = fs::read(path).ok()?;
        let saved: SavedBundle = serde_json::from_slice(&raw).ok()?;
        // Never re-run network initialization without a network bridge on cold start.
        // Old Go bundles have no cached declarations and use the offline loader.
        Some(registry.apply_verified_bundle(
            &saved.payload,
            limits,
            saved.loaded_sources.as_deref(),
        ))
    }

    pub fn handle_source_sync(
        &self,
        registry: &MusicSourceRegistry,
        payload: &MusicSourceSyncPayload,
        limits: &JsExecutionLimits,
    ) -> MusicSourceSyncResultPayload {
        self.commit_sources(registry, payload, limits, None)
    }

    pub(super) fn commit_sources(
        &self,
        registry: &MusicSourceRegistry,
        payload: &MusicSourceSyncPayload,
        limits: &JsExecutionLimits,
        reports: Option<&[gh_protocol::LoadedMusicSourceStatus]>,
    ) -> MusicSourceSyncResultPayload {
        #[derive(serde::Serialize)]
        struct SavedBundle<'a> {
            #[serde(flatten)]
            payload: &'a MusicSourceSyncPayload,
            #[serde(skip_serializing_if = "Option::is_none")]
            loaded_sources: Option<&'a [gh_protocol::LoadedMusicSourceStatus]>,
        }
        registry.apply_with_commit(payload, limits, reports, || {
            self.persist_json(
                &self.sources_json_path(),
                &SavedBundle {
                    payload,
                    loaded_sources: reports,
                },
            )
        })
    }

    pub(super) fn persist_json<T: serde::Serialize>(
        &self,
        dest: &Path,
        val: &T,
    ) -> Result<(), std::io::Error> {
        fs::create_dir_all(&self.root)?;
        let bytes = serde_json::to_vec_pretty(val)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = dest.with_extension("json.tmp");
        let tmp = tmp.with_extension(format!("{}.tmp", gh_protocol::new_id()));
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        let result = std::io::Write::write_all(&mut file, &bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = result.and_then(|_| fs::rename(&tmp, dest)) {
            let _ = fs::remove_file(tmp);
            return Err(e);
        }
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
        let cfg: TtsConfigSyncPayload = serde_json::from_slice(&raw).ok()?;
        (cfg.config_sha256 == cfg.compute_hash() && validate_config(&cfg).is_ok()).then_some(cfg)
    }

    pub fn handle_tts_sync(&self, cfg: &TtsConfigSyncPayload) -> TtsSyncResult {
        if let Err(err) = validate_config(cfg) {
            return TtsSyncResult {
                config_sha256: cfg.config_sha256.clone(),
                error: err.to_string(),
            };
        }
        let expected = cfg.compute_hash();
        let failure = if expected != cfg.config_sha256 {
            Some("语音配置摘要校验失败。")
        } else if self.persist_json(&self.tts_json_path(), cfg).is_err() {
            Some("语音配置写入失败。")
        } else {
            None
        };
        if let Some(reason) = failure {
            return TtsSyncResult {
                config_sha256: cfg.config_sha256.clone(),
                error: reason.into(),
            };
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
