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
    pub(crate) work: Arc<crate::tasks::ActiveWorkCounter>,
    pub platform: Platform,
    pub registry: Arc<MusicSourceRegistry>,
    pub config_store: AudioConfigStore,
    pub health: Arc<MusicHealthTracker>,
    pub player: Arc<AudioPlayerCoordinator>,
    pub tts: Arc<TtsRuntime>,
    pub downloads: Option<DownloadManager>,
    #[cfg(windows)]
    pub(super) native: std::sync::Mutex<Option<super::native::ActivePlayer>>,
    pub(super) play_generation: AtomicU64,
    pub(super) save_progress:
        std::sync::Mutex<Option<(String, super::helper_backend::SaveProgress)>>,
    #[cfg(windows)]
    pub(super) speech: std::sync::Mutex<Option<super::narration::SpeechQueue>>,
    pub(super) speech_generation: AtomicU64,
    pub(super) speech_outcome: std::sync::Mutex<Option<Value>>,
    /// Helper/APK 路径的活跃音乐会话（跨平台，D025）。
    pub(super) helper_music: std::sync::Mutex<Option<super::helper_backend::HelperMusicSession>>,
    /// Helper/APK 路径的活跃分段朗读会话（跨平台，D029）。
    pub(super) helper_speech:
        std::sync::Mutex<Option<std::sync::Arc<super::helper_backend::HelperSpeechSession>>>,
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
                Ok(store) => match store.recover_on_startup() {
                    Ok(_) => Some(DownloadManager::new(store)),
                    Err(err) => {
                        tracing::warn!(error = %err, "audio job recovery failed, downloads disabled");
                        None
                    }
                },
                Err(err) => {
                    tracing::warn!(error = %err, "disabling persistent audio downloads due to audio-jobs.db error");
                    None
                }
            }
        } else {
            None
        };

        Self {
            work: crate::tasks::ActiveWorkCounter::new(),
            platform: platform.clone(),
            registry,
            config_store,
            health: Arc::new(MusicHealthTracker::new()),
            player: Arc::new(AudioPlayerCoordinator::new(platform)),
            tts,
            downloads,
            #[cfg(windows)]
            native: Default::default(),
            play_generation: Default::default(),
            save_progress: Default::default(),
            #[cfg(windows)]
            speech: Default::default(),
            speech_generation: Default::default(),
            speech_outcome: Default::default(),
            helper_music: Default::default(),
            helper_speech: Default::default(),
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
        if matches!(res.state.as_str(), "synced" | "partial") {
            self.reset_source_caches();
        }
        res
    }

    pub(super) fn reset_source_caches(&self) {
        self.next_search_generation();
        self.scoped_search.write().expect("query lock").clear();
        self.health.clear();
        self.track_cache.write().expect("track cache lock").clear();
        self.track_order.write().expect("track order lock").clear();
        self.catalog_cache
            .write()
            .expect("catalog cache lock")
            .clear();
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

    pub(crate) fn prune_idle(&self) {
        let now = now_unix_ms();
        let generation = self.registry.snapshot().generation;
        {
            let mut tracks = self.track_cache.write().expect("track cache lock");
            let mut order = self.track_order.write().expect("track order lock");
            tracks.retain(|_, t| t.expires_at_ms > now && t.registry_generation == generation);
            order.retain(|key| tracks.contains_key(key));
            tracks.shrink_to_fit();
            order.shrink_to_fit();
        }
        let mut pages = self.catalog_cache.write().expect("catalog cache lock");
        pages.retain(|_, page| page.expires_at_ms > now);
        pages.shrink_to_fit();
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

    /// 按 track_id 反查其所属搜索作用域（供解码失败原地重试重新解析曲目身份）。
    pub(super) fn track_scope(&self, track_id: &str) -> Option<String> {
        let now = now_unix_ms();
        self.track_cache
            .read()
            .expect("track cache lock")
            .values()
            .find(|entry| entry.candidate.track_id == track_id && entry.expires_at_ms > now)
            .map(|entry| entry.scope_id.clone())
    }

    /// 处理 2.0 Web `music.request` 帧并返回真实结果；严禁对未接通动作误报成功（M1 修复）。
    /// Web 入口无 MCP 任务上下文：Windows 交互会话走本地 WinRT，服务模式与 Android 走 Helper `audio.*`。
    pub async fn handle_web_music_request(
        self: &Arc<Self>,
        payload: &Value,
        native: &Arc<crate::ipc::NativeHelperBridge>,
        local_playback: bool,
    ) -> Value {
        self.handle_inner(payload, None, native, local_playback)
            .await
    }

    pub(crate) async fn handle_with_progress(
        self: &Arc<Self>,
        payload: &Value,
        progress: Option<&tokio::sync::watch::Sender<Value>>,
        native: &Arc<crate::ipc::NativeHelperBridge>,
        local_playback: bool,
    ) -> Value {
        self.handle_inner(payload, progress, native, local_playback)
            .await
    }

    /// MCP 任务入口（与 Web/聊天入口共用同一音频状态机，D025）。
    pub(crate) async fn handle_with_scoped_progress(
        self: &Arc<Self>,
        payload: &Value,
        native: &Arc<crate::ipc::NativeHelperBridge>,
        local_playback: bool,
    ) -> Value {
        self.handle_inner(payload, None, native, local_playback)
            .await
    }

    pub(crate) async fn execute_speech(
        self: &Arc<Self>,
        cfg: &crate::config::CoreConfig,
        native: &Arc<crate::ipc::NativeHelperBridge>,
        local: bool,
        action: &str,
        args: &Value,
    ) -> Result<Value, String> {
        if !matches!(action, "tts.speak" | "tts.control")
            || gh_music::validate_audio_args(action, args.to_string().as_bytes()).is_err()
        {
            return Err("E_TOOL_ARGUMENTS".into());
        }
        if local {
            #[cfg(windows)]
            return if action == "tts.speak" {
                self.speak(cfg, native, args).await
            } else {
                self.speech_control(args).await
            }
            .map_err(str::to_owned);
            #[cfg(not(windows))]
            return Err("E_CAP_UNSUPPORTED".into());
        }
        if action == "tts.speak" {
            self.helper_speak(cfg, native, args).await
        } else {
            self.helper_speech_control(native, args).await
        }
    }

    pub(crate) async fn speech_request(
        self: &Arc<Self>,
        cfg: &crate::config::CoreConfig,
        native: &Arc<crate::ipc::NativeHelperBridge>,
        local: bool,
        request: &Value,
    ) -> Value {
        let id = &request["request_id"];
        let action = request["action"].as_str().unwrap_or_default();
        let remaining = request["deadline_ms"]
            .as_i64()
            .unwrap_or_default()
            .saturating_sub(now_unix_ms())
            .clamp(0, 120_000);
        if remaining == 0 {
            return json!({"request_id":id,"ok":false,"error_code":"E_TIMEOUT"});
        }
        let call = self.execute_speech(cfg, native, local, action, &request["args"]);
        match tokio::time::timeout(std::time::Duration::from_millis(remaining as u64), call).await {
            Ok(Ok(data)) => json!({"request_id":id,"ok":true,"result":data}),
            Ok(Err(message)) => {
                let code = message.split(':').next().unwrap_or_default().trim();
                let code = if code.starts_with("E_")
                    && code.len() <= 64
                    && code
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                {
                    code
                } else {
                    "E_TTS_SYNTH_FAILED"
                };
                json!({"request_id":id,"ok":false,"error_code":code})
            }
            Err(_) => json!({"request_id":id,"ok":false,"error_code":"E_TIMEOUT"}),
        }
    }

    async fn handle_inner(
        self: &Arc<Self>,
        payload: &Value,
        progress: Option<&tokio::sync::watch::Sender<Value>>,
        native: &Arc<crate::ipc::NativeHelperBridge>,
        local_playback: bool,
    ) -> Value {
        let request_id = payload["request_id"].as_str().unwrap_or_default();
        let action = payload["action"].as_str().unwrap_or_default();
        let remaining = payload["deadline_ms"]
            .as_i64()
            .map(|end| end.saturating_sub(now_unix_ms()));
        let limit=gh_protocol::music_action_timeout_ms(action);
        let duration = remaining.unwrap_or(limit).min(limit);
        if request_id.is_empty() || duration <= 0 {
            return json!({"request_id":request_id,"ok":false,"error_code":"E_MUSIC_TIMEOUT"});
        }
        let mut reply = tokio::time::timeout(
            std::time::Duration::from_millis(duration as u64),
            self.execute_audio(payload, progress, native, local_playback),
        )
        .await
        .unwrap_or_else(|_| {
            json!({"request_id":request_id,"job_id":payload["job_id"],
                                             "ok":false,"error_code":"E_MUSIC_TIMEOUT"})
        });
        if matches!(action, "music.play" | "music.control")
            && reply["ok"] == true
            && reply["result"].is_object()
        {
            let archive = self.save_progress.lock().expect("music archive lock");
            if let Some((id, progress)) = archive.as_ref() {
                let active = self.player.snapshot();
                if reply["session_id"].as_str().is_some_and(|s| s == id)
                    || (action == "music.control"
                        && active.as_ref().is_some_and(|p| p.session_id == *id))
                {
                    // A planned filename is not a successful save. Poll the producer's publication receipt.
                    let closed = progress.has_changed().is_err();
                    let published = progress.borrow().clone();
                    if let Some(path) = published {
                        reply["result"]["saved_path"] = json!(path);
                        reply["result"]["save_state"] = json!("completed");
                    } else {
                        reply["result"]["save_state"] =
                            json!(if closed { "failed" } else { "pending" });
                    }
                }
            }
        }
        reply
    }

    async fn execute_audio(
        self: &Arc<Self>,
        payload: &Value,
        progress: Option<&tokio::sync::watch::Sender<Value>>,
        native: &Arc<crate::ipc::NativeHelperBridge>,
        local_playback: bool,
    ) -> Value {
        let request_id = payload["request_id"].as_str().unwrap_or_default();
        let action = payload["action"].as_str().unwrap_or_default();
        // MCP calls carry a stable call ID but do not allocate a Web download job.
        let generated_job = (action == "music.download")
            .then(|| format!("mjob_{}", gh_protocol::sha256_hex(request_id.as_bytes())));
        let job_id = payload["job_id"]
            .as_str()
            .or_else(|| payload["args"]["job_id"].as_str())
            .filter(|id| !id.is_empty())
            .or(generated_job.as_deref());
        let scope = payload["scope_id"].as_str().unwrap_or("web");
        let strict_quality = payload["options"]["strict_quality"] == true;
        match action {
            "music.search" | "music.download" | "download.resume" | "download.cancel"
            | "download.pause" | "download.status" => {
                let result = if action == "music.search" {
                    self.search(scope, &payload["args"]).await
                } else {
                    let mut args = payload["args"].clone();
                    if action == "music.download"
                        && !local_playback
                        && self.platform == Platform::Windows
                        && args["save_dir"].as_str().unwrap_or_default().is_empty()
                    {
                        if let Ok(folder) =
                            super::helper_backend::audio_rpc(native, "audio.folder", json!({}), 3)
                                .await
                        {
                            if folder.is_string() {
                                args["save_dir"] = folder;
                            }
                        }
                    }
                    self.handle_download(
                        scope,
                        request_id,
                        job_id.unwrap_or_default(),
                        action,
                        &args,
                        strict_quality,
                        progress,
                    )
                    .await
                };
                match result {
                    Ok(result) => {
                        if matches!(action,"music.download"|"download.resume") && result["state"]=="failed" {
                            let code=result["error_code"].as_str().unwrap_or("E_MUSIC_DOWNLOAD_FAILED");
                            return json!({"request_id":request_id,"job_id":job_id,"ok":false,"error_code":code,"result":result});
                        }
                        if self.platform == Platform::Android
                            && result["state"] == "completed"
                            && matches!(action, "music.download" | "download.resume")
                        {
                            let _ = native
                                .call_method(
                                    "audio.scan",
                                    json!({"path":result["final_path"]}),
                                    std::time::Duration::from_secs(2),
                                )
                                .await;
                        }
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
                if local_playback {
                    #[cfg(windows)]
                    let reply = self.native_control(
                        sub,
                        pos,
                        vol,
                        payload["args"]["marquee_mode"].as_str(),
                    );
                    #[cfg(not(windows))]
                    let reply: Result<
                        Option<crate::audio::player::PlaybackSession>,
                        &'static str,
                    > = Err("E_PLAYER_UNAVAILABLE");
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
                } else {
                    match self.helper_music_control(native, &payload["args"]).await {
                        Ok(data) => {
                            json!({"request_id":request_id,"ok":true,"session_id":data["session_id"],"result":data})
                        }
                        Err(err) => {
                            let code = err
                                .split(':')
                                .next()
                                .unwrap_or("E_PLAYER_UNAVAILABLE")
                                .trim()
                                .to_owned();
                            json!({"request_id":request_id,"ok":false,"error_code":code,"detail":err})
                        }
                    }
                }
            }
            "music.play" => {
                let has_local_path = payload["args"]["path"]
                    .as_str()
                    .is_some_and(|p| !p.is_empty());
                if !has_local_path && self.registry.snapshot().sources.is_empty() {
                    return json!({
                        "request_id": request_id,
                        "ok": false,
                        "error_code": "E_MUSIC_NO_SOURCE",
                        "detail": "节点尚未加载可用音源"
                    });
                }
                if local_playback {
                    #[cfg(windows)]
                    let play = self
                        .play(scope, &payload["args"], strict_quality)
                        .await
                        .map_err(str::to_owned);
                    #[cfg(not(windows))]
                    let play: Result<Value, String> = Err("E_PLAYER_UNAVAILABLE".into());
                    match play {
                        Ok(result) => {
                            json!({"request_id":request_id,"ok":true,"session_id":result["session_id"],"result":result})
                        }
                        Err(code) => json!({"request_id":request_id,"ok":false,"error_code":code}),
                    }
                } else {
                    let play = self
                        .helper_play(native, scope, &payload["args"], strict_quality)
                        .await;
                    match play {
                        Ok(result) => {
                            json!({"request_id":request_id,"ok":true,"session_id":result["session_id"],"result":result})
                        }
                        Err(err) => {
                            let code = err
                                .split(':')
                                .next()
                                .unwrap_or("E_PLAYER_UNAVAILABLE")
                                .trim()
                                .to_owned();
                            json!({"request_id":request_id,"ok":false,"error_code":code,"detail":err})
                        }
                    }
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
