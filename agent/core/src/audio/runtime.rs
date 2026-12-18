//! Unified Core Audio Engine combining:
//! - Dual in-memory search caches (30m/200-entry `track_id` cache + catalog query cache keyed by
//!   `(platform, registry_generation, scope_id, normalized_query, page)` — NEVER caching raw URLs)
//! - `MusicSourceRegistry` + `MusicHealthTracker`
//! - `AudioPlayerCoordinator` + `TtsRuntime` + `DownloadManager`
//! - Handles both legacy MCP audio tools and 2.0 `music_jobs_v1` WSS frames (Stage 4 M08).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use gh_js_host::JsExecutionLimits;
use gh_music::{
    parse_search_intent, rank_search_candidates, MusicHealthTracker, MusicSourceRegistry,
    TrackCandidate,
};
use gh_protocol::{
    now_unix_ms, MusicSourceSyncPayload, MusicSourceSyncResultPayload, MusicSourceVerifyPayload,
    MusicSourceVerifyReply, Platform, TtsConfigSyncPayload, TtsSyncResult,
};
use serde_json::{json, Value};

use crate::audio::downloads::DownloadManager;
use crate::audio::player::AudioPlayerCoordinator;
use crate::audio::storage::AudioJobStore;
use crate::audio::sync::{create_registry_and_hydrate, AudioConfigStore};
use crate::audio::tts::TtsRuntime;

pub const TRACK_CACHE_TTL_MS: i64 = 30 * 60 * 1000;
pub const MAX_TRACK_CACHE_ENTRIES: usize = 200;

#[derive(Debug, Clone)]
struct CachedTrack {
    candidate: TrackCandidate,
    registry_generation: u64,
    scope_id: String,
    expires_at_ms: i64,
}

#[derive(Debug, Clone)]
struct CachedCatalogPage {
    tracks: Vec<TrackCandidate>,
    expires_at_ms: i64,
}

pub struct CoreAudioRuntime {
    pub platform: Platform,
    pub registry: Arc<MusicSourceRegistry>,
    pub config_store: AudioConfigStore,
    pub health: Arc<MusicHealthTracker>,
    pub player: Arc<AudioPlayerCoordinator>,
    pub tts: Arc<TtsRuntime>,
    pub downloads: Option<DownloadManager>,
    search_generation: AtomicU64,
    track_cache: RwLock<HashMap<String, CachedTrack>>,
    track_order: RwLock<VecDeque<String>>,
    catalog_cache: RwLock<HashMap<String, CachedCatalogPage>>,
}

impl CoreAudioRuntime {
    pub fn open(platform: Platform, audio_root: PathBuf, enable_downloads: bool) -> Self {
        let (registry, config_store) = create_registry_and_hydrate(audio_root);
        let persisted_tts = config_store.load_tts_config();
        let tts = Arc::new(TtsRuntime::new(persisted_tts));
        let downloads = if enable_downloads && matches!(platform, Platform::Windows | Platform::Android)
        {
            match AudioJobStore::open(&config_store.jobs_db_path()) {
                Ok(store) => {
                    let _ = store.recover_on_startup();
                    Some(DownloadManager::new(store))
                }
                Err(err) => {
                    tracing::warn!(error = %err, "disabling persistent audio downloads due to audio-jobs.db error");
                    None
                }
            }
        } else {
            None
        };

        Self {
            platform: platform.clone(),
            registry,
            config_store,
            health: Arc::new(MusicHealthTracker::new()),
            player: Arc::new(AudioPlayerCoordinator::new(platform)),
            tts,
            downloads,
            search_generation: AtomicU64::new(1),
            track_cache: RwLock::new(HashMap::new()),
            track_order: RwLock::new(VecDeque::new()),
            catalog_cache: RwLock::new(HashMap::new()),
        }
    }

    pub fn sources_bundle_hash(&self) -> String {
        self.registry.snapshot().bundle_hash.clone()
    }

    pub fn tts_config_hash(&self) -> String {
        self.tts.config_hash()
    }

    pub fn apply_source_sync(
        &self,
        payload: &MusicSourceSyncPayload,
    ) -> MusicSourceSyncResultPayload {
        let res = self.config_store.handle_source_sync(
            &self.registry,
            payload,
            &JsExecutionLimits::default(),
        );
        if payload.sources.is_empty() {
            // Empty bundle clears caches & health state completely (Stage 4 M01).
            self.health.clear();
            self.track_cache.write().expect("track cache lock").clear();
            self.track_order.write().expect("track order lock").clear();
            self.catalog_cache.write().expect("catalog cache lock").clear();
        }
        res
    }

    pub fn verify_source(&self, payload: &MusicSourceVerifyPayload) -> MusicSourceVerifyReply {
        self.config_store.handle_source_verify(
            &self.registry,
            payload,
            &JsExecutionLimits::default(),
        )
    }

    pub fn apply_tts_sync(&self, cfg: &TtsConfigSyncPayload) -> TtsSyncResult {
        let res = self.config_store.handle_tts_sync(cfg);
        if res.error.is_empty() {
            self.tts.update_config(cfg.clone());
        }
        res
    }

    /// Begin a new search query generation so stale out-of-order search results cannot overwrite
    /// a newer query (Stage 4 M02: typing "胡歌 忘记时间" after an earlier query).
    pub fn next_search_generation(&self) -> u64 {
        self.search_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_search_generation(&self) -> u64 {
        self.search_generation.load(Ordering::SeqCst)
    }

    /// Store ranked candidates in both the catalog page cache and bounded 30m/200-item `track_id`
    /// cache scoped by `(registry_generation, scope_id)`. Never stores raw audio URLs.
    pub fn cache_search_results(
        &self,
        search_gen: u64,
        scope_id: &str,
        platform: &str,
        raw_query: &str,
        page: i32,
        limit: usize,
        raw_candidates: Vec<TrackCandidate>,
    ) -> Option<Vec<TrackCandidate>> {
        if search_gen < self.current_search_generation() {
            // Discard stale late-arriving search response.
            return None;
        }
        let intent = parse_search_intent(raw_query);
        let ranked = rank_search_candidates(&intent, raw_candidates, limit);
        let reg_gen = self.registry.snapshot().generation;
        let now = now_unix_ms();
        let expires = now + TRACK_CACHE_TTL_MS;

        let catalog_key = format!(
            "{platform}|{reg_gen}|{scope_id}|{}|{page}",
            intent.normalized_query
        );
        self.catalog_cache.write().expect("catalog cache lock").insert(
            catalog_key,
            CachedCatalogPage {
                tracks: ranked.clone(),
                expires_at_ms: expires,
            },
        );

        let mut tc = self.track_cache.write().expect("track cache lock");
        let mut order = self.track_order.write().expect("track order lock");
        for track in &ranked {
            tc.insert(
                track.track_id.clone(),
                CachedTrack {
                    candidate: track.clone(),
                    registry_generation: reg_gen,
                    scope_id: scope_id.to_owned(),
                    expires_at_ms: expires,
                },
            );
            order.push_back(track.track_id.clone());
            while tc.len() > MAX_TRACK_CACHE_ENTRIES {
                if let Some(oldest) = order.pop_front() {
                    tc.remove(&oldest);
                } else {
                    break;
                }
            }
        }
        Some(ranked)
    }

    /// Look up a cached `track_id` only if valid for the current `(registry_generation, scope_id)`
    /// and within the 30-minute TTL (prevents playing a wrong song after source switch/restart).
    pub fn lookup_cached_track(&self, scope_id: &str, track_id: &str) -> Option<TrackCandidate> {
        let now = now_unix_ms();
        let reg_gen = self.registry.snapshot().generation;
        self.track_cache
            .read()
            .expect("track cache lock")
            .get(track_id)
            .filter(|entry| {
                entry.expires_at_ms > now
                    && entry.scope_id == scope_id
                    && entry.registry_generation == reg_gen
            })
            .map(|e| e.candidate.clone())
    }

    /// 处理 2.0 Web `music.request` 帧并返回真实结果；严禁对未接通动作误报成功（M1 修复）。
    pub fn handle_web_music_request(&self, payload: &Value) -> Value {
        let request_id = payload
            .get("request_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let action = payload.get("action").and_then(|v| v.as_str()).unwrap_or("");
        let job_id = payload.get("job_id").and_then(|v| v.as_str());

        match action {
            "download.status" => {
                let Some(dm) = &self.downloads else {
                    return json!({
                        "request_id": request_id,
                        "ok": false,
                        "error_code": "E_CAP_UNSUPPORTED",
                        "detail": "当前设备未启用持久化下载作业库"
                    });
                };
                let jobs = dm.store().list_jobs(50).unwrap_or_default();
                json!({
                    "request_id": request_id,
                    "ok": true,
                    "result": { "jobs": jobs }
                })
            }
            "download.pause" => {
                let Some(jid) = job_id.or_else(|| payload.pointer("/args/job_id").and_then(|v| v.as_str())) else {
                    return json!({ "request_id": request_id, "ok": false, "error_code": "E_TOOL_ARGUMENTS" });
                };
                if let Some(dm) = &self.downloads {
                    if let Ok(Some(rec)) = dm.pause(jid) {
                        return json!({
                            "request_id": request_id,
                            "job_id": rec.job_id,
                            "ok": true,
                            "result": { "state": rec.state, "offset_bytes": rec.offset_bytes }
                        });
                    }
                }
                json!({ "request_id": request_id, "ok": false, "error_code": "E_MUSIC_DOWNLOAD_FAILED" })
            }
            "download.cancel" => {
                let Some(jid) = job_id.or_else(|| payload.pointer("/args/job_id").and_then(|v| v.as_str())) else {
                    return json!({ "request_id": request_id, "ok": false, "error_code": "E_TOOL_ARGUMENTS" });
                };
                if let Some(dm) = &self.downloads {
                    if let Ok(Some(rec)) = dm.cancel(jid) {
                        return json!({
                            "request_id": request_id,
                            "job_id": rec.job_id,
                            "ok": true,
                            "result": { "state": rec.state }
                        });
                    }
                }
                json!({ "request_id": request_id, "ok": false, "error_code": "E_MUSIC_DOWNLOAD_FAILED" })
            }
            "music.control" => {
                let sub = payload
                    .pointer("/args/action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("status");
                let pos = payload.pointer("/args/position_ms").and_then(|v| v.as_i64());
                let vol = payload
                    .pointer("/args/volume_pct")
                    .and_then(|v| v.as_i64())
                    .map(|v| v as i32);
                match self.player.control_action(sub, pos, vol) {
                    Ok(snap) => json!({
                        "request_id": request_id,
                        "ok": true,
                        "session_id": snap.as_ref().map(|s| s.session_id.clone()),
                        "result": {
                            "status": snap.as_ref().map(|s| s.state.as_str()).unwrap_or("stopped"),
                            "engine": self.player.engine_name(),
                            "playback": snap
                        }
                    }),
                    Err(reason) => json!({
                        "request_id": request_id,
                        "ok": false,
                        "error_code": "E_PLAYER_UNAVAILABLE",
                        "detail": reason
                    }),
                }
            }
            "music.search" => {
                if self.registry.snapshot().sources.is_empty() {
                    return json!({
                        "request_id": request_id,
                        "ok": false,
                        "error_code": "E_MUSIC_NO_SOURCE",
                        "detail": "节点尚未加载可用音源"
                    });
                }
                json!({
                    "request_id": request_id,
                    "ok": false,
                    "error_code": "E_CAP_UNSUPPORTED",
                    "detail": "当前 Rust Core 尚未接入在线曲库搜索执行器"
                })
            }
            "music.play" => {
                if self.registry.snapshot().sources.is_empty() {
                    return json!({
                        "request_id": request_id,
                        "ok": false,
                        "error_code": "E_MUSIC_NO_SOURCE",
                        "detail": "节点尚未加载可用音源"
                    });
                }
                json!({
                    "request_id": request_id,
                    "ok": false,
                    "error_code": "E_PLAYER_UNAVAILABLE",
                    "detail": "原生音频播放器 IPC 尚未就绪，拒绝伪报播放成功"
                })
            }
            "music.download" | "download.resume" => {
                if self.downloads.is_none() {
                    return json!({
                        "request_id": request_id,
                        "job_id": job_id,
                        "ok": false,
                        "error_code": "E_CAP_UNSUPPORTED",
                        "detail": "当前设备未启用持久化下载功能"
                    });
                }
                json!({
                    "request_id": request_id,
                    "job_id": job_id,
                    "ok": false,
                    "error_code": "E_MUSIC_DOWNLOAD_FAILED",
                    "detail": "在线音源流下载传输通道尚未接通，拒绝伪报下载成功"
                })
            }
            _ => json!({
                "request_id": request_id,
                "job_id": job_id,
                "ok": false,
                "error_code": "E_TOOL_ARGUMENTS",
                "detail": format!("不支持的音乐动作 `{action}`")
            }),
        }
    }
}
