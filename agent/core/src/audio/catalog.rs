//! Network-dependent catalog actions. The media worker receives only approved source scripts,
//! recording identifiers and search terms. Paths and job ownership stay in Core.
use super::{AudioJobRecord, CoreAudioRuntime};
use gh_music::{
    detect_version_tag, media, parse_search_intent, QualityTier, TrackCandidate, VersionTag,
};
use gh_protocol::{
    now_unix_ms, sha256_hex, MusicSourceSyncPayload, MusicSourceSyncResultPayload,
    MusicSourceVerifyPayload, MusicSourceVerifyReply, Platform,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, &'static str>;
const FAILED: &str = "E_MUSIC_DOWNLOAD_FAILED";
const INVALID: &str = "E_TOOL_ARGUMENTS";
const MISSING: &str = "E_MUSIC_TRACK_NOT_FOUND";

impl CoreAudioRuntime {
    pub(super) fn environment(&self) -> &'static str {
        if self.platform == Platform::Android {
            "mobile"
        } else {
            "desktop"
        }
    }

    pub async fn verify_online(&self, p: &MusicSourceVerifyPayload) -> MusicSourceVerifyReply {
        match media::verify(
            &p.script,
            &p.platforms,
            p.check_lossless,
            self.environment(),
        )
        .await
        {
            Ok(report) => MusicSourceVerifyReply {
                id: p.id.clone(),
                report: serde_json::value::to_raw_value(&report).ok(),
                error: String::new(),
            },
            Err(code) => MusicSourceVerifyReply {
                id: p.id.clone(),
                report: None,
                error: code.into(),
            },
        }
    }

    pub async fn sync_from_controller(
        &self,
        cfg: &crate::config::CoreConfig,
        mut p: MusicSourceSyncPayload,
    ) -> MusicSourceSyncResultPayload {
        let loaded = async {
            if p.sources.len() > gh_protocol::MAX_MUSIC_SOURCES
                || gh_protocol::music_bundle_hash(&p.sources) != p.bundle_hash
            {
                return Err("音源包摘要或数量错误。");
            }
            let mut ids = std::collections::HashSet::new();
            let previous = self.registry.snapshot();
            let client = crate::transport::connect::build_controller_http_client(cfg)
                .map_err(|_| "无法创建音源同步客户端。")?;
            for item in &mut p.sources {
                if item.id.is_empty()
                    || item.id.len() > 128
                    || !item
                        .id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                    || !ids.insert(item.id.clone())
                    || item.sha256.len() != 64
                {
                    return Err("音源标识无效或重复。");
                }
                let path = std::mem::take(&mut item.fetch_url);
                if item.script.is_empty() {
                    if let Some(local) = previous.sources.iter().find(|s| s.sha256 == item.sha256) {
                        item.script = local.script.clone();
                    } else {
                        let prefix = format!("/api/agent/music/sources/{}?", item.id);
                        if !path.starts_with(&prefix)
                            || path.len() > 2048
                            || path.contains('#')
                            || path.chars().any(char::is_control)
                        {
                            return Err("音源下载路径无效。");
                        }
                        let failed = "音源下载失败或票据已失效。";
                        let mut reply = client
                            .get(format!("{}{}", cfg.server.trim_end_matches('/'), path))
                            .header("X-GhostHand-Device", &cfg.device_id)
                            .bearer_auth(&cfg.token)
                            .send()
                            .await
                            .map_err(|_| failed)?;
                        if reply.status() != reqwest::StatusCode::OK {
                            return Err(failed);
                        }
                        let mut bytes = Vec::new();
                        while let Some(chunk) = reply.chunk().await.map_err(|_| failed)? {
                            if bytes.len() + chunk.len() > gh_protocol::MAX_MUSIC_SCRIPT {
                                return Err("音源脚本过大。");
                            }
                            bytes.extend_from_slice(&chunk);
                        }
                        item.script =
                            String::from_utf8(bytes).map_err(|_| "音源脚本不是 UTF-8。")?;
                    }
                }
                if item.script.len() > gh_protocol::MAX_MUSIC_SCRIPT
                    || sha256_hex(item.script.as_bytes()) != item.sha256
                {
                    return Err("音源脚本校验失败。");
                }
            }
            Ok(())
        }
        .await;
        if let Err(reason) = loaded {
            return MusicSourceSyncResultPayload {
                operation_id: p.operation_id,
                applied_bundle_hash: self.sources_bundle_hash(),
                state: "failed".into(),
                detail: reason.into(),
                loaded_sources: vec![],
                applied_at: now_unix_ms(),
            };
        }
        self.sync_online(&p).await
    }

    pub async fn sync_online(&self, p: &MusicSourceSyncPayload) -> MusicSourceSyncResultPayload {
        let _lock = self.sync_lock.lock().await;
        let failure = |reason: &str| MusicSourceSyncResultPayload {
            operation_id: p.operation_id.clone(),
            applied_bundle_hash: self.sources_bundle_hash(),
            state: "failed".into(),
            detail: reason.into(),
            loaded_sources: vec![],
            applied_at: now_unix_ms(),
        };
        if p.sources.len() > gh_protocol::MAX_MUSIC_SOURCES
            || gh_protocol::music_bundle_hash(&p.sources) != p.bundle_hash
        {
            return failure("音源包摘要或数量无效。");
        }
        if p.sources.is_empty() {
            return self.apply_source_sync(p);
        }
        let result = media::request(
            json!({"action":"load","sources":p.sources,"environment":self.environment()}),
        )
        .await;
        let mut reply = match result {
            Ok(r) => r,
            Err(e) => return failure(e),
        };
        let Ok(reports) = serde_json::from_value::<Vec<gh_protocol::LoadedMusicSourceStatus>>(
            reply.metadata["sources"].take(),
        ) else {
            return failure("音源加载结果无效。");
        };
        let mut result = self.registry.apply_verified_bundle(
            p,
            &gh_js_host::JsExecutionLimits::default(),
            Some(&reports),
        );
        if matches!(result.state.as_str(), "synced" | "partial") {
            self.next_search_generation();
            self.health.clear();
            let mut active = p.clone();
            active.sources.retain(|s| {
                reports
                    .iter()
                    .any(|r| r.id == s.id && r.state == "loaded" && r.sha256 == s.sha256)
            });
            active.bundle_hash = result.applied_bundle_hash.clone();
            if self
                .config_store
                .persist_json(&self.config_store.sources_json_path(), &active)
                .is_err()
            {
                result.detail = "音源已加载，持久化失败。".into();
                result.state = "partial".into();
            }
        }
        result
    }

    pub(super) fn sources(&self) -> Result<(u64, Value)> {
        let snapshot = self.registry.snapshot();
        if snapshot.sources.is_empty() {
            return Err("E_MUSIC_NO_SOURCE");
        }
        Ok((snapshot.generation,Value::Array(snapshot.sources.iter().map(|s|json!({
            "id":s.id,"name":s.name,"version":s.version,"priority":s.priority,"sha256":s.sha256,"script":s.script
        })).collect())))
    }

    pub(super) async fn search(&self, scope: &str, args: &Value) -> Result<Value> {
        let keyword = args["keyword"].as_str().ok_or(INVALID)?.trim();
        let platform = args["platform"].as_str().unwrap_or("all");
        let page = args["page"].as_i64().unwrap_or(1);
        let limit = args["limit"].as_i64().unwrap_or(10);
        if keyword.is_empty()
            || keyword.len() > 1024
            || !(1..=50).contains(&limit)
            || !(1..=10000).contains(&page)
        {
            return Err(INVALID);
        }
        let (generation, sources) = self.sources()?;
        let key = format!(
            "{platform}|{generation}|{scope}|{}|{page}|{limit}",
            parse_search_intent(keyword).normalized_query
        );
        let search = self.begin_search(scope);
        let (tracks, identities) = if let Some(cached) = self.cached_page(&key) {
            cached
        } else {
            let reply = media::request(
                json!({"action":"search","sources":sources,"platform":platform,"keyword":keyword,
                "page":page,"limit":limit,"environment":self.environment()}),
            )
            .await?;
            let tracks = reply.metadata["tracks"]
                .as_array()
                .ok_or("E_MUSIC_SEARCH_FAILED")?
                .iter()
                .filter_map(candidate)
                .collect();
            (tracks, reply.metadata["identities"].clone())
        };
        let _guard = self.sync_lock.lock().await;
        if generation != self.registry.snapshot().generation {
            return Err("E_MUSIC_SOURCE_CHANGED");
        }
        let ranked = self
            .store_search(
                scope,
                search,
                platform,
                keyword,
                page as i32,
                limit as usize,
                tracks,
                identities,
            )
            .ok_or("E_MUSIC_SEARCH_STALE")?;
        let candidates: Vec<_> = ranked
            .iter()
            .map(|track| {
                let mut row = json!(track);
                row["qualities"] = Value::Array(
                    track
                        .qualities
                        .iter()
                        .map(|q| json!({"quality":q,"verified":false}))
                        .collect(),
                );
                row
            })
            .collect();
        Ok(json!({"candidates":candidates}))
    }

    pub(super) fn recording(&self, scope: &str, args: &Value) -> Result<Value> {
        if let Some(id) = args["track_id"].as_str() {
            if let Some((track, identity)) = self.cached_recording(scope, id) {
                let mut value = json!(track);
                value["identity"] = identity;
                return Ok(value);
            }
            if args["song_id"].as_str().is_none() {
                return Err(MISSING);
            }
        }
        let platform = serde_json::from_value(args["platform"].clone()).map_err(|_| INVALID)?;
        let song = args["song_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or(INVALID)?;
        let id = gh_music::format_track_id(platform, song);
        if args["track_id"].as_str().is_some_and(|s| s != id) {
            return Err(INVALID);
        }
        let title = args["title"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(song);
        Ok(
            json!({"track_id":id,"song_id":song,"platform":platform,"title":title,
            "artist":args["artist"].as_str().unwrap_or_default(),"album":args["album"].as_str().unwrap_or_default()}),
        )
    }

    pub(super) async fn handle_download(
        &self,
        scope: &str,
        request: &str,
        job: &str,
        action: &str,
        args: &Value,
        progress: Option<&tokio::sync::watch::Sender<Value>>,
    ) -> Result<Value> {
        let dm = self.downloads.as_ref().ok_or("E_CAP_UNSUPPORTED")?;
        if !job.starts_with("mjob_")
            || job.len() > 80
            || !job.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err(INVALID);
        }
        let store = dm.store();
        let current = || {
            store
                .get_job(job)
                .ok()
                .flatten()
                .filter(|r| r.scope_id == scope)
        };
        let row = if action == "music.download" {
            if let Some(old) = current() {
                if old.request_id != request {
                    return Err(INVALID);
                }
                return Ok(snapshot(&old));
            }
            let rec = self.recording(scope, args)?;
            let quality = args["quality"].as_str().unwrap_or("flac");
            QualityTier::from_wire(quality).ok_or(INVALID)?;
            let folder = folder(
                &self.platform,
                args["save_dir"].as_str().unwrap_or_default(),
            )?;
            let options = json!({"dir":folder,"overwrite":args["overwrite"]==true,"lyric":args["include_lyric"]==true});
            let now = now_unix_ms();
            let fresh = AudioJobRecord {
                job_id: job.into(),
                request_id: request.into(),
                request_hash: sha256_hex(format!("{scope}|{rec}|{quality}|{options}").as_bytes()),
                scope_id: scope.into(),
                track_id: rec["track_id"].as_str().ok_or(INVALID)?.into(),
                recording_json: rec.to_string(),
                options_json: options.to_string(),
                quality: quality.into(),
                source_hash: None,
                state: "queued".into(),
                attempt_id: None,
                offset_bytes: 0,
                total_bytes: None,
                resource_tag: None,
                part_path: None,
                final_path: String::new(),
                file_sha256: None,
                error_code: None,
                created_at: now,
                updated_at: now,
            };
            let (row, created) = store.create_or_get(&fresh).map_err(|_| FAILED)?;
            if !created {
                return Ok(snapshot(&row));
            }
            row
        } else {
            let old = current().ok_or(FAILED)?;
            match action {
                "download.status" => return Ok(snapshot(&old)),
                "download.pause" | "download.cancel" => {
                    let changed = if action == "download.pause" {
                        dm.pause(job)
                    } else {
                        dm.cancel(job)
                    };
                    return changed.ok().flatten().as_ref().map(snapshot).ok_or(FAILED);
                }
                "download.resume" if matches!(old.state.as_str(), "paused" | "failed") => old,
                _ => return Err(INVALID),
            }
        };
        let attempt = gh_protocol::new_id();
        if !store
            .claim_resolution(job, &row.state, &attempt)
            .map_err(|_| FAILED)?
        {
            return Err(FAILED);
        }
        let result = async {
            let input: Value = serde_json::from_str(&row.recording_json).map_err(|_| FAILED)?;
            let options: Value = serde_json::from_str(&row.options_json).map_err(|_| FAILED)?;
            let dir = folder(&self.platform, options["dir"].as_str().ok_or(INVALID)?)?;
            let snapshot_src = self.registry.snapshot();
            if snapshot_src.sources.is_empty() {
                return Err("E_MUSIC_NO_SOURCE");
            }
            let generation = snapshot_src.generation;
            let title_str = input["title"].as_str().unwrap_or("track").to_owned();
            let artist_str = input["artist"].as_str().unwrap_or_default().to_owned();
            let platform_str = input["platform"].as_str().unwrap_or("wy");
            let music_info = input.get("identity").cloned().unwrap_or_else(|| input.clone());
            let expected_duration_ms = input["duration_ms"].as_u64().filter(|n| *n > 0);
            let quality = QualityTier::from_wire(&row.quality).ok_or(INVALID)?;

            if let Some(tx) = progress {
                tx.send_replace(json!({
                    "state": "resolving",
                    "track_id": row.track_id,
                    "title": title_str,
                    "artist": artist_str,
                    "quality": row.quality
                }));
            }

            let source_items: Vec<gh_protocol::MusicSourceItem> = snapshot_src
                .sources
                .iter()
                .map(|s| gh_protocol::MusicSourceItem {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    version: s.version.clone(),
                    priority: s.priority,
                    sha256: s.sha256.clone(),
                    script: s.script.clone(),
                    fetch_url: String::new(),
                    verified_platforms: Default::default(),
                    failed_platforms: Default::default(),
                })
                .collect();
            let engine = gh_music::RustMediaEngine::from_env();
            let resolved = engine
                .resolve_track_url(&source_items, platform_str, &row.quality, &music_info)
                .await
                .map_err(|e| e.as_code())?;

            if self.registry.snapshot().generation != generation {
                return Err("E_MUSIC_SOURCE_CHANGED");
            }
            if !current().is_some_and(|r| r.attempt_id.as_ref() == Some(&attempt)) {
                return Err(FAILED);
            }

            let ext = match resolved.quality {
                QualityTier::K128 | QualityTier::K320 => "mp3",
                _ => "flac",
            };
            let stem = if artist_str.is_empty() {
                title_str.clone()
            } else {
                format!("{artist_str} - {title_str}")
            };
            let stem: String = stem
                .chars()
                .filter(|c| !c.is_control() && !r#"\/:*?"<>|"#.contains(*c))
                .take(72)
                .collect();
            let filename = format!("{}.{}", stem.trim_matches([' ', '.']), ext);
            if !gh_music::valid_audio_filename(&filename) {
                return Err(INVALID);
            }
            let path = if !row.final_path.is_empty() {
                PathBuf::from(&row.final_path)
            } else {
                dir.join(filename)
            };
            if !store.ready_to_transfer(job, &attempt, &path).map_err(|_| FAILED)? {
                return Err(FAILED);
            }

            let outcome = dm
                .execute_streamed_download(
                    job,
                    &resolved.url,
                    &resolved.headers,
                    quality,
                    expected_duration_ms,
                    options["overwrite"] == true,
                    None,
                    Some(&attempt),
                    |bytes, total| {
                        if let Some(tx) = progress {
                            tx.send_replace(json!({
                                "state": "transferring",
                                "track_id": row.track_id,
                                "title": title_str,
                                "artist": artist_str,
                                "quality": row.quality,
                                "received_bytes": bytes,
                                "total_bytes": total
                            }));
                        }
                    },
                )
                .await
                .map_err(|_| FAILED)?;

            let mut result = json!(outcome);
            result["received_bytes"] = json!(outcome.size_bytes);
            if options["lyric"] == true && outcome.lyric_path.is_none() {
                result["lyric_warning"] = json!("音频已保存，未能获取或写入歌词。");
            }
            result["track_id"] = json!(row.track_id);
            result["title"] = json!(title_str);
            result["artist"] = json!(artist_str);
            result["overwrite"] = options["overwrite"].clone();
            result["include_lyric"] = options["lyric"].clone();
            Ok(result)
        }
        .await;
        if let Err(code) = result {
            let _ = store.fail_resolution(job, &attempt, code);
            if let Some(active) = current().filter(|r| {
                matches!(r.state.as_str(), "paused" | "cancelled" | "completed")
                    || r.attempt_id.as_ref().is_some_and(|a| a != &attempt)
            }) {
                return Ok(snapshot(&active));
            }
        }
        result
    }
}

fn snapshot(row: &AudioJobRecord) -> Value {
    json!({"job_id":row.job_id,"state":row.state,"track_id":row.track_id,"offset_bytes":row.offset_bytes,
        "total_bytes":row.total_bytes,"file_sha256":row.file_sha256,"final_path":row.final_path,
        "quality":row.quality,"error_code":row.error_code})
}

fn folder(platform: &Platform, raw: &str) -> Result<PathBuf> {
    let dir = if !raw.is_empty() {
        if raw.starts_with(['\\'])
            || raw.starts_with("//")
            || raw.contains('\0')
            || raw.split(['\\', '/']).any(|s| s == "..")
        {
            return Err(INVALID);
        }
        Path::new(raw).to_owned()
    } else if platform == &Platform::Android {
        PathBuf::from("/sdcard/Music/GhostHand")
    } else {
        let profile = std::env::var_os("USERPROFILE").ok_or(FAILED)?;
        let home = PathBuf::from(profile);
        if home.ends_with("systemprofile") {
            return Err("E_PLAYER_UNAVAILABLE");
        }
        home.join("Music").join("GhostHand")
    };
    if !dir.is_absolute() || dir.ancestors().any(|p| p.is_symlink()) {
        return Err(INVALID);
    }
    Ok(dir)
}

fn candidate(row: &Value) -> Option<TrackCandidate> {
    let platform: gh_music::MusicPlatform = serde_json::from_value(row["platform"].clone()).ok()?;
    let id = row["track_id"].as_str()?;
    let song = id.strip_prefix(&format!("trk_{}_", platform.as_str()))?;
    let title = row["title"].as_str()?;
    let artist = row["artist"].as_str().unwrap_or_default();
    let album = row["album"].as_str().unwrap_or_default();
    if song.is_empty()
        || [song, title, artist, album]
            .iter()
            .any(|s| s.contains("://") || s.len() > 1024 || s.chars().any(char::is_control))
    {
        return None;
    }
    let version = detect_version_tag(title, artist, album);
    let qualities = row["available_qualities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .filter(|q| QualityTier::from_wire(q).is_some())
        .map(str::to_owned)
        .collect();
    Some(TrackCandidate {
        track_id: id.to_owned(),
        platform,
        song_id: song.to_owned(),
        title: title.to_owned(),
        artist: artist.to_owned(),
        album: album.to_owned(),
        duration_ms: row["duration_ms"].as_u64(),
        version_tag: version,
        is_original: version == VersionTag::Original,
        qualities,
    })
}
