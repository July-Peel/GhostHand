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
    identity: Value,
    registry_generation: u64,
    scope_id: String,
    expires_at_ms: i64,
}

#[derive(Debug, Clone)]
struct CachedCatalogPage {
    tracks: Vec<TrackCandidate>,
    identities: Value,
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
    #[cfg(windows)]
    pub(super) native: std::sync::Mutex<Option<super::native::ActivePlayer>>,
    #[cfg(windows)]
    pub(super) play_generation: AtomicU64,
    #[cfg(windows)]
    pub(super) speech: std::sync::Mutex<Option<super::narration::SpeechQueue>>,
    #[cfg(windows)]
    pub(super) speech_generation: AtomicU64,
    pub(super) sync_lock: tokio::sync::Mutex<()>,
    search_generation: AtomicU64,
    scoped_search: RwLock<HashMap<String, u64>>,
    track_cache: RwLock<HashMap<String, CachedTrack>>,
    track_order: RwLock<VecDeque<String>>,
    catalog_cache: RwLock<HashMap<String, CachedCatalogPage>>,
}

impl CoreAudioRuntime {
    pub fn open(platform: Platform, audio_root: PathBuf, enable_downloads: bool) -> Self {
        let (registry, config_store) = create_registry_and_hydrate(audio_root);
        let persisted_tts = config_store.load_tts_config();
        let tts = Arc::new(TtsRuntime::new(persisted_tts));
        let downloads = if enable_downloads
            && matches!(platform, Platform::Windows | Platform::Android)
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
            #[cfg(windows)]
            native: Default::default(),
            #[cfg(windows)]
            play_generation: Default::default(),
            #[cfg(windows)]
            speech: Default::default(),
            #[cfg(windows)]
            speech_generation: Default::default(),
            sync_lock: Default::default(),
            search_generation: AtomicU64::new(1),
            scoped_search: Default::default(),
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
            self.catalog_cache
                .write()
                .expect("catalog cache lock")
                .clear();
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
        if search_gen != self.current_search_generation() {
            // Discard stale late-arriving search response.
            return None;
        }
        self.store_page(
            scope_id,
            platform,
            raw_query,
            page,
            limit,
            raw_candidates,
            Value::Null,
        )
    }

    pub(super) fn begin_search(&self, scope: &str) -> u64 {
        let mut queries = self.scoped_search.write().expect("query lock");
        if queries.len() >= 256 {
            if let Some(oldest) = queries
                .iter()
                .min_by_key(|(_, generation)| *generation)
                .map(|(k, _)| k.clone())
            {
                queries.remove(&oldest);
            }
        }
        let current = self.next_search_generation();
        queries.insert(scope.to_owned(), current);
        current
    }

    pub(super) fn store_search(
        &self,
        scope: &str,
        generation: u64,
        platform: &str,
        query: &str,
        page: i32,
        limit: usize,
        tracks: Vec<TrackCandidate>,
        ids: Value,
    ) -> Option<Vec<TrackCandidate>> {
        let queries = self.scoped_search.read().ok()?;
        if queries.get(scope) != Some(&generation) {
            return None;
        }
        self.store_page(scope, platform, query, page, limit, tracks, ids)
    }

    fn store_page(
        &self,
        scope_id: &str,
        platform: &str,
        raw_query: &str,
        page: i32,
        limit: usize,
        raw_candidates: Vec<TrackCandidate>,
        identities: Value,
    ) -> Option<Vec<TrackCandidate>> {
        let intent = parse_search_intent(raw_query);
        let ranked = rank_search_candidates(&intent, raw_candidates, limit);
        let reg_gen = self.registry.snapshot().generation;
        let now = now_unix_ms();
        let expires = now + TRACK_CACHE_TTL_MS;

        let catalog_key = format!(
            "{platform}|{reg_gen}|{scope_id}|{}|{page}|{limit}",
            intent.normalized_query
        );
        let mut pages = self.catalog_cache.write().expect("catalog cache lock");
        pages.retain(|_, page| page.expires_at_ms > now);
        if pages.len() >= 64 {
            if let Some(oldest) = pages
                .iter()
                .min_by_key(|(_, p)| p.expires_at_ms)
                .map(|(k, _)| k.clone())
            {
                pages.remove(&oldest);
            }
        }
        pages.insert(
            catalog_key,
            CachedCatalogPage {
                tracks: ranked.clone(),
                identities: identities.clone(),
                expires_at_ms: expires,
            },
        );

        drop(pages);
        let mut tc = self.track_cache.write().expect("track cache lock");
        let mut order = self.track_order.write().expect("track order lock");
        for track in &ranked {
            tc.insert(
                format!("{scope_id}|{}", track.track_id),
                CachedTrack {
                    candidate: track.clone(),
                    identity: identities[&track.track_id].clone(),
                    registry_generation: reg_gen,
                    scope_id: scope_id.to_owned(),
                    expires_at_ms: expires,
                },
            );
            let key = format!("{scope_id}|{}", track.track_id);
            order.retain(|k| k != &key);
            order.push_back(key);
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
        self.cached_recording(scope_id, track_id).map(|(t, _)| t)
    }
    pub(super) fn cached_recording(
        &self,
        scope_id: &str,
        track_id: &str,
    ) -> Option<(TrackCandidate, Value)> {
        let now = now_unix_ms();
        let reg_gen = self.registry.snapshot().generation;
        self.track_cache
            .read()
            .expect("track cache lock")
            .get(&format!("{scope_id}|{track_id}"))
            .filter(|entry| {
                entry.expires_at_ms > now
                    && entry.scope_id == scope_id
                    && entry.registry_generation == reg_gen
            })
            .map(|e| (e.candidate.clone(), e.identity.clone()))
    }

    pub(super) fn cached_page(&self, key: &str) -> Option<(Vec<TrackCandidate>, Value)> {
        let now = now_unix_ms();
        self.catalog_cache
            .read()
            .ok()?
            .get(key)
            .filter(|p| p.expires_at_ms > now)
            .map(|p| (p.tracks.clone(), p.identities.clone()))
    }

    /// 处理 2.0 Web `music.request` 帧并返回真实结果；严禁对未接通动作误报成功（M1 修复）。
    pub async fn handle_web_music_request(&self, payload: &Value) -> Value {
        self.handle_with_progress(payload, None).await
    }

    pub(crate) async fn handle_with_progress(
        &self,
        payload: &Value,
        progress: Option<&tokio::sync::watch::Sender<Value>>,
    ) -> Value {
        let request_id = payload["request_id"].as_str().unwrap_or_default();
        let action = payload["action"].as_str().unwrap_or_default();
        let job_id = payload["job_id"]
            .as_str()
            .or_else(|| payload["args"]["job_id"].as_str());
        let scope = payload["scope_id"].as_str().unwrap_or("web");
        if request_id.is_empty()
            || payload["deadline_ms"]
                .as_i64()
                .is_some_and(|d| d <= now_unix_ms())
        {
            return json!({"request_id":request_id,"ok":false,"error_code":"E_MUSIC_TIMEOUT"});
        }
        match action {
            "music.search" | "music.download" | "download.resume" | "download.cancel"
            | "download.pause" | "download.status" => {
                let result = if action == "music.search" {
                    self.search(scope, &payload["args"]).await
                } else {
                    self.handle_download(
                        scope,
                        request_id,
                        job_id.unwrap_or_default(),
                        action,
                        &payload["args"],
                        progress,
                    )
                    .await
                };
                match result {
                    Ok(result) => {
                        json!({"request_id":request_id,"job_id":job_id,"ok":true,"result":result})
                    }
                    Err(code) => {
                        json!({"request_id":request_id,"job_id":job_id,"ok":false,"error_code":code})
                    }
                }
            }
            "music.control" => {
                let sub = payload
                    .pointer("/args/action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("status");
                let pos = payload
                    .pointer("/args/position_ms")
                    .and_then(|v| v.as_i64());
                let vol = payload
                    .pointer("/args/volume_pct")
                    .and_then(|v| v.as_i64())
                    .map(|v| v as i32);
                #[cfg(windows)]
                let reply = self.native_control(sub, pos, vol);
                #[cfg(not(windows))]
                let reply = self.player.control_action(sub, pos, vol);
                match reply {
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
            "music.play" => {
                if self.registry.snapshot().sources.is_empty() {
                    return json!({
                        "request_id": request_id,
                        "ok": false,
                        "error_code": "E_MUSIC_NO_SOURCE",
                        "detail": "节点尚未加载可用音源"
                    });
                }
                #[cfg(windows)]
                let play = tokio::time::timeout(
                    std::time::Duration::from_secs(28),
                    self.play(scope, &payload["args"]),
                )
                .await
                .unwrap_or(Err("E_MUSIC_TIMEOUT"));
                #[cfg(not(windows))]
                let play: Result<Value, &str> = Err("E_PLAYER_UNAVAILABLE");
                match play {
                    Ok(result) => {
                        json!({"request_id":request_id,"ok":true,"session_id":result["session_id"],"result":result})
                    }
                    Err(code) => json!({"request_id":request_id,"ok":false,"error_code":code}),
                }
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
