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
        p.allowed_hosts.clear();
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
        let result = self.config_store.commit_sources(
            &self.registry,
            p,
            &gh_js_host::JsExecutionLimits::default(),
            Some(&reports),
        );
        if matches!(result.state.as_str(), "synced" | "partial") {
            self.reset_source_caches();
        }
        result
    }

    pub(super) async fn search(&self, scope: &str, args: &Value) -> Result<Value> {
        let keyword = args["keyword"].as_str().ok_or(INVALID)?.trim();
        let platform = args["platform"].as_str().unwrap_or("all");
        let page = args["page"].as_i64().unwrap_or(1);
        let limit = args["limit"].as_i64().unwrap_or(10);
        if keyword.is_empty()
            || keyword.chars().count() > 200
            || !(1..=30).contains(&limit)
            || !(1..=20).contains(&page)
        {
            return Err(INVALID);
        }
        let snapshot = self.registry.snapshot();
        if snapshot.sources.is_empty() {
            return Err("E_MUSIC_NO_SOURCE");
        }
        let generation = snapshot.generation;
        let key = format!(
            "{platform}|{generation}|{scope}|{}|{page}|{limit}",
            parse_search_intent(keyword).normalized_query
        );
        let search = self.begin_search(scope);
        let (tracks, identities) = if let Some(cached) = self.cached_page(&key) {
            cached
        } else {
            let reply = media::search_registry(
                snapshot,
                &self.health,
                keyword,
                platform,
                page as u32,
                limit as u32,
            )
            .await?;
            let rows = &reply.candidates;
            if rows.is_empty() && !reply.warnings.is_empty() {
                return Err("E_MUSIC_SEARCH_FAILED");
            }
            let errors: Vec<_> = reply
                .warnings
                .iter()
                .filter_map(|s| s.split_once(": "))
                .map(|(platform, error)| json!({"platform":platform,"error":error}))
                .collect();
            let mut identities = json!({"_partial_errors":errors,"_total":reply.total});
            let mut tracks = Vec::new();
            for row in rows {
                if let Some(track) = candidate(row) {
                    identities[&track.track_id] = row["music_info"].clone();
                    tracks.push(track);
                }
            }
            (tracks, identities)
        };
        let _guard = self.sync_lock.lock().await;
        if generation != self.registry.snapshot().generation {
            return Err("E_MUSIC_SOURCE_CHANGED");
        }
        let errors = identities
            .get("_partial_errors")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let total = identities["_total"].as_u64().unwrap_or(tracks.len() as u64);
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
        let names: Vec<_> = self
            .registry
            .snapshot()
            .sources
            .iter()
            .map(|s| s.name.clone())
            .collect();
        Ok(
            json!({"candidates":candidates,"tracks":candidates,"total":total,"page":page,"limit":limit,
                  "keyword":keyword,"active_sources":names,"partial_errors":errors}),
        )
    }

    /// Resolve explicit selector (locked to 1 recording) or `keyword` (up to 3 ranked fallback
    /// candidates, aligned with Stage 4 M03 #1 and Go `musicSelection.resolve`).
    pub(super) async fn recordings(&self, scope: &str, args: &Value) -> Result<Vec<Value>> {
        if let Ok(row) = self.recording_by_id(scope, args) {
            return Ok(vec![row]);
        }
        let Some(keyword) = args["keyword"].as_str().filter(|v| !v.trim().is_empty()) else {
            return self.recording_by_id(scope, args).map(|r| vec![r]);
        };
        let page = self
            .search(
                scope,
                &json!({
                    "keyword": keyword,
                    "platform": args["platform"].as_str().unwrap_or("all"),
                    "limit": 3
                }),
            )
            .await?;
        let mut out = Vec::new();
        if let Some(items) = page["candidates"].as_array() {
            for item in items.iter().take(3) {
                if let Some(id) = item["track_id"].as_str() {
                    if let Ok(rec) = self.recording_by_id(scope, &json!({"track_id": id})) {
                        out.push(rec);
                    }
                }
            }
        }
        if out.is_empty() {
            return Err(MISSING);
        }
        Ok(out)
    }

    pub(super) async fn recording(&self, scope: &str, args: &Value) -> Result<Value> {
        self.recordings(scope, args)
            .await?
            .into_iter()
            .next()
            .ok_or(MISSING)
    }

    fn recording_by_id(&self, scope: &str, args: &Value) -> Result<Value> {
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
        let identity = gh_music::PlatformMusicInfo {
            platform,
            song_id: song.into(),
            title: title.into(),
            artist: args["artist"].as_str().unwrap_or_default().into(),
            album: args["album"].as_str().unwrap_or_default().into(),
            duration_ms: None,
            extra: Value::Null,
        }
        .to_lx_music_info();
        Ok(
            json!({"track_id":id,"song_id":song,"identity":identity,"platform":platform,"title":title,
            "artist":args["artist"].as_str().unwrap_or_default(),"album":args["album"].as_str().unwrap_or_default()}),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_download(
        &self,
        scope: &str,
        request: &str,
        job: &str,
        action: &str,
        args: &Value,
        strict_quality: bool,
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
            let candidates = self.recordings(scope, args).await?;
            let rec = candidates[0].clone();
            let alt_recordings: Vec<Value> = candidates.into_iter().skip(1).collect();
            let quality = args["quality"].as_str().unwrap_or("flac");
            QualityTier::from_wire(quality).ok_or(INVALID)?;
            let folder = folder(
                &self.platform,
                args["save_dir"].as_str().unwrap_or_default(),
            )?;
            let filename = args["filename"].as_str().unwrap_or_default();
            if !filename.is_empty() && !gh_music::valid_audio_filename(filename) {
                return Err(INVALID);
            }
            let options = json!({
                "dir": folder,
                "filename": filename,
                "overwrite": args["overwrite"] == true,
                "lyric": args["include_lyric"] == true,
                "strict_quality": strict_quality,
                "alt_recordings": alt_recordings,
            });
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
                "download.resume"
                    if matches!(old.state.as_str(), "paused" | "failed" | "waiting_network") =>
                {
                    old
                }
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
        let _work = self.work.acquire();
        let mut guard = ResolutionGuard {
            store,
            job,
            attempt: &attempt,
            armed: true,
        };
        let run = async {
            let input: Value = serde_json::from_str(&row.recording_json).map_err(|_| FAILED)?;
            let options: Value = serde_json::from_str(&row.options_json).map_err(|_| FAILED)?;
            let effective_strict = strict_quality || options["strict_quality"] == true;
            let mut candidate_records = vec![input];
            if let Some(alts) = options["alt_recordings"].as_array() {
                candidate_records.extend(alts.iter().cloned());
            }
            let dir = folder(&self.platform, options["dir"].as_str().ok_or(INVALID)?)?;
            let snapshot_src = self.registry.snapshot();
            if snapshot_src.sources.is_empty() {
                return Err("E_MUSIC_NO_SOURCE");
            }
            let generation = snapshot_src.generation;
            let quality = QualityTier::from_wire(&row.quality).ok_or(INVALID)?;
            let engine = gh_music::RustMediaEngine::from_env();

            let mut final_hit = None;
            let mut last_err: &'static str = FAILED;
            for cand_rec in &candidate_records {
                let title_str = cand_rec["title"].as_str().unwrap_or("track").to_owned();
                let artist_str = cand_rec["artist"].as_str().unwrap_or_default().to_owned();
                let expected_duration_ms = cand_rec["duration_ms"].as_u64().filter(|n| *n > 0);
                if let Some(tx) = progress {
                    tx.send_replace(json!({
                        "state": "resolving",
                        "track_id": cand_rec["track_id"].as_str().unwrap_or(&row.track_id),
                        "title": title_str,
                        "artist": artist_str,
                        "quality": row.quality,
                        "save_dir": dir, "overwrite": options["overwrite"], "include_lyric": options["lyric"],
                        "offset_bytes": row.offset_bytes, "total_bytes": row.total_bytes
                    }));
                }

                let mut selection = match gh_music::AudioSelection::new_with_options(
                    &snapshot_src,
                    &self.health,
                    cand_rec,
                    quality,
                    effective_strict,
                    &[],
                ) {
                    Ok(sel) => sel,
                    Err(e) => {
                        last_err = e.as_code();
                        continue;
                    }
                };
                let mut retries = 3;
                let cand_outcome = loop {
                    if self.registry.snapshot().generation != generation {
                        return Err("E_MUSIC_SOURCE_CHANGED");
                    }
                    let choice = match selection.next(&engine, &self.health).await {
                        Ok(c) => c,
                        Err(e) => {
                            last_err = e.as_code();
                            break None;
                        }
                    };
                    let source = choice.source;
                    let resolved = &choice.resolved;

                    if self.registry.snapshot().generation != generation {
                        return Err("E_MUSIC_SOURCE_CHANGED");
                    }
                    if !current().is_some_and(|r| r.attempt_id.as_ref() == Some(&attempt)) {
                        return Err(FAILED);
                    }

                    let ext = match resolved.quality {
                        QualityTier::K128 | QualityTier::K192 | QualityTier::K320 => "mp3",
                        _ => "flac",
                    };
                    let custom = options["filename"].as_str().unwrap_or_default();
                    let filename = track_filename(custom, &title_str, &artist_str, ext)?;
                    let path = dir.join(filename);
                    let cand_rec_json = cand_rec.to_string();
                    let identity = sha256_hex(
                        &serde_json::to_vec(&(
                            &cand_rec_json,
                            &row.quality,
                            resolved.quality.as_str(),
                            &source.id,
                            &source.sha256,
                            choice.platform,
                            &choice.song_id,
                        ))
                        .map_err(|_| FAILED)?,
                    );
                    let lyric = if options["lyric"] == true {
                        tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            engine.choice_lyric(&choice),
                        )
                        .await
                        .ok()
                        .flatten()
                    } else {
                        None
                    };
                    if self.registry.snapshot().generation != generation {
                        return Err("E_MUSIC_SOURCE_CHANGED");
                    }
                    if !store
                        .bind_transfer(job, &attempt, &path, Some(&identity))
                        .map_err(|_| FAILED)?
                    {
                        return Err(FAILED);
                    }

                    let outcome = dm
                        .execute_streamed_download(
                            job,
                            &resolved.url,
                            &resolved.headers,
                            resolved.quality,
                            expected_duration_ms,
                            options["overwrite"] == true,
                            lyric.as_deref(),
                            Some(&attempt),
                            |bytes, total| {
                                if let Some(tx) = progress {
                                    tx.send_replace(json!({
                                        "state": "transferring",
                                        "track_id": cand_rec["track_id"].as_str().unwrap_or(&row.track_id),
                                        "title": title_str,
                                        "artist": artist_str,
                                        "quality": row.quality,
                                        "save_dir": dir, "overwrite": options["overwrite"], "include_lyric": options["lyric"],
                                        "received_bytes": bytes,
                                        "total_bytes": total
                                    }));
                                }
                            },
                        )
                        .await;
                    match outcome {
                        Ok(done) => {
                            if self.registry.snapshot().generation == generation {
                                choice.success(&self.health);
                            }
                            break Some((done, source, title_str.clone(), artist_str.clone(), cand_rec["track_id"].as_str().unwrap_or(&row.track_id).to_owned()));
                        }
                        Err(super::DownloadError::IntegrityFailed(code)) => {
                            if self.registry.snapshot().generation != generation {
                                return Err("E_MUSIC_SOURCE_CHANGED");
                            }
                            choice.failure(&self.health, &code);
                            last_err = match code.as_str() {
                                "E_MUSIC_TIMEOUT" => "E_MUSIC_TIMEOUT",
                                "E_MUSIC_RATE_LIMIT" => "E_MUSIC_RATE_LIMIT",
                                "E_MUSIC_TRIAL" => "E_MUSIC_TRIAL",
                                _ => FAILED,
                            };
                            if retries == 0 || !selection.has_more() {
                                break None;
                            }
                            if !store.retry_resolution(job, &attempt).map_err(|_| FAILED)? {
                                return Err("E_CANCELLED");
                            }
                            retries -= 1;
                            if let Some(tx) = progress {
                                tx.send_replace(json!({"state":"resolving","track_id":cand_rec["track_id"].as_str().unwrap_or(&row.track_id),"title":title_str,
                                "artist":artist_str,"quality":row.quality,"save_dir":dir,
                                "overwrite":options["overwrite"],"include_lyric":options["lyric"],
                                "offset_bytes":0,"received_bytes":0,"total_bytes":null}));
                            }
                        }
                        Err(super::DownloadError::DiskFull) => return Err("E_DISK_FULL"),
                        Err(super::DownloadError::StaleOrCancelled) => return Err("E_CANCELLED"),
                        Err(_) => return Err(FAILED),
                    }
                };
                if let Some(hit) = cand_outcome {
                    final_hit = Some(hit);
                    break;
                }
                if !store.retry_resolution(job, &attempt).unwrap_or(false) {
                    // May still be in `resolving` state if selection failed before transfer started.
                    if !current().is_some_and(|r| r.state == "resolving" && r.attempt_id.as_deref() == Some(&attempt)) {
                        break;
                    }
                }
            }

            let Some((outcome, source, title_str, artist_str, resolved_track_id)) = final_hit else {
                // Transient network outage with saved partial progress -> `waiting_network` instead of losing resume state (M06).
                if matches!(last_err, "E_MUSIC_TIMEOUT" | "E_MUSIC_RATE_LIMIT")
                    && current().is_some_and(|r| r.offset_bytes > 0)
                {
                    let _ = store.mark_waiting_network(job, &attempt, last_err);
                    if let Some(waiting) = current() {
                        return Ok(snapshot(&waiting));
                    }
                }
                return Err(last_err);
            };

            let mut result = json!(outcome);
            result["requested_quality"] = json!(quality.as_str());
            result["resolved_by_source"] = json!(source.name);
            result["received_bytes"] = json!(outcome.size_bytes);
            if options["lyric"] == true && outcome.lyric_path.is_none() {
                result["lyric_warning"] = json!("音频已保存，未能获取或写入歌词。");
            }
            result["track_id"] = json!(resolved_track_id);
            result["title"] = json!(title_str);
            result["artist"] = json!(artist_str);
            result["overwrite"] = options["overwrite"].clone();
            result["include_lyric"] = options["lyric"].clone();
            Ok(result)
        };
        let result = tokio::select! {
            biased;
            _ = store.interrupted(job, &attempt) => Err("E_CANCELLED"),
            result = run => result,
        };
        guard.armed = false;
        if let Err(code) = result {
            let _ = store.fail_resolution(job, &attempt, code);
            if let Some(active) = current().filter(|r| {
                matches!(r.state.as_str(), "paused" | "cancelled" | "completed" | "failed")
                    || r.attempt_id.as_ref().is_some_and(|a| a != &attempt)
            }) {
                return Ok(snapshot(&active));
            }
        }
        result
    }
}

// Dropping the request future (deadline or disconnect) must not leave a permanent running job.
struct ResolutionGuard<'a> {
    store: &'a super::AudioJobStore,
    job: &'a str,
    attempt: &'a str,
    armed: bool,
}

impl Drop for ResolutionGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self
                .store
                .fail_resolution(self.job, self.attempt, "E_CANCELLED");
        }
    }
}

fn snapshot(row: &AudioJobRecord) -> Value {
    let recording: Value = serde_json::from_str(&row.recording_json).unwrap_or_default();
    let options: Value = serde_json::from_str(&row.options_json).unwrap_or_default();
    let mut result = json!({
        "job_id":row.job_id, "state":row.state, "track_id":row.track_id,
        "title":recording["title"], "artist":recording["artist"],
        "offset_bytes":row.offset_bytes, "received_bytes":row.offset_bytes, "total_bytes":row.total_bytes,
        "quality":row.quality, "requested_quality":row.quality, "error_code":row.error_code,
        "save_dir":options["dir"], "include_lyric":options["lyric"], "overwrite":options["overwrite"]
    });
    let path = Path::new(&row.final_path);
    if let Some(name) = path.file_name().and_then(|v| v.to_str()) {
        result["filename"] = json!(name);
    }
    if row.state == "completed" {
        result["final_path"] = json!(row.final_path);
        result["file_sha256"] = json!(row.file_sha256);
        result["size_bytes"] = json!(row.offset_bytes);
        result["format"] = json!(path.extension().and_then(|v| v.to_str()));
    }
    result
}

pub(super) fn track_filename(
    custom: &str,
    title_str: &str,
    artist_str: &str,
    ext: &str,
) -> Result<String> {
    let raw = if !custom.is_empty() {
        custom.to_owned()
    } else {
        format!("{artist_str} - {title_str}")
            .trim_matches([' ', '-'])
            .to_owned()
    };
    let mut stem: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || r#"\/:*?"<>|"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim_matches([' ', '.'])
        .chars()
        .take(120)
        .collect();
    if stem.is_empty() {
        stem = "GhostHand".into();
    }
    if !gh_music::valid_audio_filename(&stem) {
        stem.insert(0, '_');
    }
    let suffix = format!(".{ext}");
    let filename = if stem.to_ascii_lowercase().ends_with(&suffix) {
        stem
    } else {
        format!("{stem}{suffix}")
    };
    if !gh_music::valid_audio_filename(&filename) {
        return Err(INVALID);
    }
    Ok(filename)
}

pub(super) fn folder(platform: &Platform, raw: &str) -> Result<PathBuf> {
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
    // Android exposes the platform-owned shared storage root through /sdcard.
    #[cfg(any(target_os = "android", all(target_os = "linux", feature = "android-module")))]
    let dir = if let Ok(relative) = dir.strip_prefix("/sdcard") {
        std::fs::canonicalize("/sdcard")
            .map_err(|_| FAILED)?
            .join(relative)
    } else {
        dir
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
        pic: row["pic"]
            .as_str()
            .filter(|s| {
                (s.starts_with("https://") || s.starts_with("http://"))
                    && s.len() <= 1024
                    && !s.chars().any(char::is_control)
            })
            .unwrap_or_default()
            .to_owned(),
    })
}
