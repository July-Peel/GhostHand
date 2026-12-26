//! 2.0 Web Music Request orchestration (`music_requests`, Stage 3 D07.2 & D07.3).
//!
//! Enforces:
//! - Idempotency key + normalized `request_hash` (same key + different params => 409).
//! - Short-term in-memory search cache (5 min TTL, expired => 410 Gone, never persists raw URLs/tokens).
//! - Strict separation of `request_id`, `job_id`, and `session_id`; terminal states immutable.

use std::collections::HashMap;
use std::sync::RwLock;

use super::contract::{safe_result, validate};
use gh_protocol::{new_id, now_unix_ms, sha256_hex, MessageType};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

use crate::db::{DbError, SqliteStore};
use crate::http::sse::CoreEventBus;

pub const SEARCH_CACHE_TTL_MS: i64 = 5 * 60 * 1000;
pub const NORMAL_REQUEST_RETENTION_MS: i64 = 24 * 3600 * 1000;
pub const DOWNLOAD_REQUEST_RETENTION_MS: i64 = 30 * 24 * 3600 * 1000;

#[derive(Debug, Error)]
pub enum MusicRequestError {
    #[error("不支持的音乐操作类型。")]
    InvalidAction,
    #[error("音乐操作参数或分页游标无效。")]
    InvalidArguments,
    #[error("当前版本不支持严格音质。")]
    StrictUnsupported,
    #[error("缺少幂等键 Idempotency-Key。")]
    MissingIdempotencyKey,
    #[error("幂等键已用于不同参数的请求（409）。")]
    IdempotencyConflict,
    #[error("设备离线或不支持 2.0 音乐请求协议（music_jobs_v1）。")]
    DeviceUnavailable,
    #[error("音乐请求不存在。")]
    NotFound,
    #[error("搜索结果已过期，请重新搜索。")]
    SearchExpired,
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateMusicRequestInput {
    pub action: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub args: Option<serde_json::Value>,
    #[serde(default)]
    pub params: Option<serde_json::Value>,
    #[serde(default)]
    pub options: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MusicRequestDto {
    pub request_id: String,
    pub device_id: String,
    pub action: String,
    pub state: String,
    pub job_id: Option<String>,
    pub session_id: Option<String>,
    pub result: Option<serde_json::Value>,
    pub error_code: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

struct EphemeralSearchEntry {
    result: serde_json::Value,
    expires_at: i64,
}

pub struct MusicRequestService {
    main: SqliteStore,
    events: CoreEventBus,
    search_cache: RwLock<HashMap<String, EphemeralSearchEntry>>,
    progress_cache: RwLock<HashMap<String, serde_json::Value>>,
    version_seq: std::sync::atomic::AtomicU64,
}

impl MusicRequestService {
    pub fn new(main: SqliteStore, events: CoreEventBus) -> Self {
        Self {
            main,
            events,
            search_cache: RwLock::new(HashMap::new()),
            progress_cache: RwLock::new(HashMap::new()),
            version_seq: std::sync::atomic::AtomicU64::new(1),
        }
    }

    pub fn is_valid_action(action: &str) -> bool {
        matches!(
            action,
            "music.search"
                | "music.play"
                | "music.control"
                | "music.download"
                | "download.pause"
                | "download.resume"
                | "download.cancel"
                | "download.status"
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_or_get_idempotent(
        &self,
        user_id: i64,
        device_id: &str,
        idempotency_key: &str,
        action: &str,
        args: &serde_json::Value,
        options: Option<&serde_json::Value>,
        peer_generation: Option<u64>,
        strict_quality_supported: bool,
    ) -> Result<(MusicRequestDto, bool), MusicRequestError> {
        if !Self::is_valid_action(action) {
            return Err(MusicRequestError::InvalidAction);
        }
        let ikey = idempotency_key.trim();
        if ikey.is_empty() || ikey.len() > 128 {
            return Err(MusicRequestError::MissingIdempotencyKey);
        }

        let canonical_hash = sha256_hex(
            serde_json::json!({
                "action": action,
                "device_id": device_id,
                "args": args,
                "options": options
            })
            .to_string()
            .as_bytes(),
        );

        let now = now_unix_ms();
        let expires_at = if action == "music.download" {
            now + DOWNLOAD_REQUEST_RETENTION_MS
        } else {
            now + NORMAL_REQUEST_RETENTION_MS
        };
        let req_id = format!("mreq_{}", new_id());
        let job_id = if action == "music.download" {
            Some(format!("mjob_{}", new_id()))
        } else {
            args.get("job_id")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        };

        let validation = validate(action, args, options, strict_quality_supported);
        let dev = device_id.to_owned();
        let ikey_owned = ikey.to_owned();
        let action_owned = action.to_owned();
        let res = self.main.write_result(move |tx| -> Result<(String, bool), MusicRequestError> {
                let existing: Option<(String, String)> = tx.query_row(
                    "SELECT request_id, request_hash FROM music_requests
                     WHERE user_id=?1 AND device_id=?2 AND idempotency_key=?3",
                    params![user_id, dev, ikey_owned], |r| Ok((r.get(0)?, r.get(1)?)),
                ).optional().map_err(DbError::Sqlite)?;
                if let Some((rid, hash)) = existing {
                    if hash != canonical_hash {
                        return Err(MusicRequestError::IdempotencyConflict);
                    }
                    return Ok((rid, false));
                }
                validation?;
                let generation = peer_generation.ok_or(MusicRequestError::DeviceUnavailable)?;
                let online: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM devices d JOIN device_credentials c ON c.device_id=d.id
                     WHERE d.id=?1 AND d.conn_gen=?2 AND d.conn_state='online' AND c.revoked_at IS NULL
                       AND d.is_demo=0 AND d.platform IN ('windows','android')
                       AND NOT EXISTS(SELECT 1 FROM device_ssh_credentials WHERE device_id=d.id)
                       AND (?3='download.status' OR EXISTS(
                           SELECT 1 FROM json_each(d.mcp_tools) m WHERE json_extract(m.value,'$.name')=
                           CASE WHEN ?3 LIKE 'download.%' THEN 'music.download' ELSE ?3 END)))",
                    params![dev, generation,action_owned], |r| r.get(0),
                ).map_err(DbError::Sqlite)?;
                if !online {
                    return Err(MusicRequestError::DeviceUnavailable);
                }
                if action_owned=="download.resume" {
                    let duplicate:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM music_requests
                        WHERE user_id=?1 AND device_id=?2 AND job_id=?3 AND action='download.resume'
                        AND state IN ('accepted','sent','running'))",params![user_id,dev,job_id],|r|r.get(0))
                        .map_err(DbError::Sqlite)?;
                    if duplicate {return Err(MusicRequestError::InvalidArguments);}
                }
                if action_owned.starts_with("download.") {
                    let owned: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM music_requests
                         WHERE user_id=?1 AND device_id=?2 AND job_id=?3 AND action='music.download')",
                        params![user_id, dev, job_id], |r| r.get(0),
                    ).map_err(DbError::Sqlite)?;
                    if !owned {
                        return Err(MusicRequestError::NotFound);
                    }
                }

                tx.execute(
                    "INSERT INTO music_requests(
                        request_id, user_id, device_id, idempotency_key, request_hash,
                        action, state, job_id, created_at, updated_at, expires_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'accepted', ?7, ?8, ?8, ?9)",
                    params![
                        req_id,
                        user_id,
                        dev,
                        ikey_owned,
                        canonical_hash,
                        action_owned,
                        job_id,
                        now,
                        expires_at
                    ],
                )
                .map_err(DbError::Sqlite)?;

                Ok((req_id, true))
            }).await?;
        let (rid, created) = res?;
        let dto = self.get_request(user_id, device_id, &rid).await?;
        let send = created && dto.state == "accepted";
        Ok((dto, send))
    }

    /// Reconcile uncertain downloads using read-only status requests bound to the
    /// original owner. Never resend a download, resume, or play action.
    pub(crate) async fn reconcile_downloads(
        &self,
        peer: &crate::agents::ConnectedPeer,
    ) -> Result<(), MusicRequestError> {
        if !peer.music_jobs_v1 || !peer.music_download_manage {
            return Ok(());
        }
        let dev = peer.device_id.clone();
        let jobs: Vec<(i64, String)> = self
            .main
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT user_id, job_id FROM music_requests
                 WHERE device_id=?1 AND action='music.download' AND state='unknown'
                   AND job_id IS NOT NULL AND expires_at>?2 ORDER BY created_at DESC LIMIT 50",
                )?;
                let rows =
                    stmt.query_map(params![dev, now_unix_ms()], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect()
            })
            .await?;
        for (user, job) in jobs {
            let args = json!({"job_id": job});
            let key = format!("reconcile_{}_{}", peer.conn_gen, job);
            let (dto, new) = self
                .create_or_get_idempotent(
                    user,
                    &peer.device_id,
                    &key,
                    "download.status",
                    &args,
                    None,
                    Some(peer.conn_gen),
                    peer.music_strict_quality,
                )
                .await?;
            if !new {
                continue;
            }
            self.dispatch(peer, &dto, args, None).await?;
        }
        Ok(())
    }

    /// Read-only player refreshes must not accumulate durable jobs or create
    /// SSE feedback loops. The pending reply owns its slot until drop/timeout.
    pub(crate) async fn playback_status(
        &self, peer:&crate::agents::ConnectedPeer, user:i64,
    ) -> Result<Value,String> {
        if !peer.music_engine_ready || !peer.music_jobs_v1 {
            return Err("设备不支持播放器状态查询。".into());
        }
        let id=format!("mreq_live_{}",new_id());
        let reply=peer.register_scoped_pending(id.clone(),Some(id.clone()),
            crate::agents::peer::ReplySource::PlaybackStatus)?;
        let payload=json!({"request_id":id,"action":"music.control","args":{"action":"status"},
            "scope_id":format!("web_{user}"),"deadline_ms":now_unix_ms()+4000});
        let response=tokio::time::timeout(std::time::Duration::from_secs(5),async{
            peer.send_zero_seq(MessageType::MusicRequest,&payload).await?;
            reply.await.map_err(|_|"播放器状态查询期间连接已断开。".to_owned())
        }).await.map_err(|_|"播放器状态查询超时。")??;
        if !response.error.is_empty() {return Err("设备无法获取播放状态。".into());}
        let raw:Value=response.data.as_ref().and_then(|v|serde_json::from_str(v.get()).ok())
            .ok_or("设备未返回播放状态。")?;
        let mut result=safe_result("music.control",&raw,None).ok_or("播放器状态无效。")?;
        for key in ["saved_path","resolved_by_source"] {
            if let Some(obj)=result.as_object_mut() {obj.remove(key);}
            if let Some(obj)=result.get_mut("playback").and_then(Value::as_object_mut) {obj.remove(key);}
        }
        result["request_id"]=json!(id);
        Ok(result)
    }

    pub(crate) async fn dispatch(
        &self,
        peer: &crate::agents::ConnectedPeer,
        dto: &MusicRequestDto,
        args: Value,
        options: Option<Value>,
    ) -> Result<(), MusicRequestError> {
        let rid = dto.request_id.clone();
        let scope = self
            .main
            .read(move |db| {
                db.query_row(
                    "SELECT user_id FROM music_requests WHERE request_id=?1",
                    [rid],
                    |r| r.get::<_, i64>(0),
                )
            })
            .await?;
        let wire = json!({
            "scope_id":format!("web_{scope}"),
            "request_id": dto.request_id, "action": dto.action, "args": args,
            "options": options, "job_id": dto.job_id, "deadline_ms": dto.created_at.saturating_add(gh_protocol::music_action_timeout_ms(&dto.action)),
        });
        if !matches!(
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                peer.send_zero_seq(MessageType::MusicRequest, &wire)
            )
            .await,
            Ok(Ok(()))
        ) {
            let failure = json!({"request_id": dto.request_id, "ok": false, "error_code": "E_DEVICE_OFFLINE"});
            self.handle_agent_event(
                &dto.device_id,
                peer.conn_gen,
                &MessageType::MusicResult,
                &failure,
            )
            .await?;
            return Err(MusicRequestError::DeviceUnavailable);
        }
        let request = dto.request_id.clone();
        let updated = self
            .main
            .write(move |tx| {
                tx.execute(
                    "UPDATE music_requests SET state='sent',updated_at=?1
                        WHERE request_id=?2 AND state='accepted'",
                    params![now_unix_ms(), request],
                )
            })
            .await?;
        if updated > 0 {
            self.notify(&dto.request_id, &dto.device_id, "sent");
        }
        Ok(())
    }

    pub async fn get_request(
        &self,
        user_id: i64,
        device_id: &str,
        request_id: &str,
    ) -> Result<MusicRequestDto, MusicRequestError> {
        let dev = device_id.to_owned();
        let rid = request_id.to_owned();
        let row: Option<(String, String, Option<String>, Option<String>, Option<String>, Option<String>, i64, i64)> = self
            .main
            .read(move |conn| {
                conn.query_row(
                    "SELECT action, state, job_id, session_id, result_json, error_code, created_at, updated_at
                     FROM music_requests
                     WHERE request_id = ?1 AND user_id = ?2 AND device_id = ?3",
                    params![rid, user_id, dev],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    },
                )
                .optional()
            })
            .await?;

        let Some((
            action,
            state,
            job_id,
            session_id,
            result_json,
            error_code,
            created_at,
            updated_at,
        )) = row
        else {
            return Err(MusicRequestError::NotFound);
        };

        let result = if action == "music.search" && state == "succeeded" {
            let now = now_unix_ms();
            let cache = self.search_cache.read().expect("search cache lock");
            match cache.get(request_id) {
                Some(entry) if entry.expires_at > now => Some(entry.result.clone()),
                _ => return Err(MusicRequestError::SearchExpired),
            }
        } else if state == "running" {
            self.progress_cache
                .read()
                .expect("progress cache lock")
                .get(request_id)
                .cloned()
                .or_else(|| result_json.and_then(|s| serde_json::from_str(&s).ok()))
        } else {
            result_json.and_then(|s| serde_json::from_str(&s).ok())
        };

        let result = result.and_then(|v| safe_result(&action, &v, job_id.as_deref()));
        Ok(MusicRequestDto {
            request_id: request_id.to_owned(),
            device_id: device_id.to_owned(),
            action,
            state,
            job_id,
            session_id,
            result,
            error_code,
            created_at,
            updated_at,
        })
    }

    pub async fn list_requests(
        &self,
        user_id: i64,
        device_id: &str,
        action_filter: Option<&str>,
        state_filter: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<MusicRequestDto>, Option<String>), MusicRequestError> {
        if action_filter.is_some_and(|a| !Self::is_valid_action(a))
            || state_filter.is_some_and(|s| {
                !matches!(
                    s,
                    "accepted"
                        | "sent"
                        | "running"
                        | "unknown"
                        | "failed"
                        | "succeeded"
                        | "cancelled"
                )
            })
        {
            return Err(MusicRequestError::InvalidArguments);
        }
        let (ts, id) = match cursor {
            Some(c) => {
                let (ts, id) = c
                    .split_once(':')
                    .ok_or(MusicRequestError::InvalidArguments)?;
                if !id.starts_with("mreq_") || id.len() > 128 {
                    return Err(MusicRequestError::InvalidArguments);
                }
                (
                    ts.parse::<i64>()
                        .map_err(|_| MusicRequestError::InvalidArguments)?,
                    id.to_owned(),
                )
            }
            None => (i64::MAX, String::new()),
        };
        let cap = limit.clamp(1, 50);
        let dev = device_id.to_owned();
        let act = action_filter.map(str::to_owned);
        let state = state_filter.map(str::to_owned);
        let mut rows: Vec<MusicRequestDto> = self.main.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT request_id, action, state, job_id, session_id, result_json, error_code, created_at, updated_at
                 FROM music_requests
                 WHERE user_id=?1 AND device_id=?2 AND (?3 IS NULL OR action=?3)
                   AND (?4 IS NULL OR state=?4) AND (created_at, request_id) < (?5, ?6)
                 ORDER BY created_at DESC, request_id DESC LIMIT ?7",
            )?;
            let rows = stmt.query_map(params![user_id, dev, act, state, ts, id, cap + 1], |r| {
                let rjson: Option<String> = r.get(5)?;
                let action: String = r.get(1)?;
                let job_id: Option<String> = r.get(3)?;
                let result = rjson.and_then(|s| serde_json::from_str(&s).ok())
                    .and_then(|v| safe_result(&action, &v, job_id.as_deref()));
                Ok(MusicRequestDto {
                    request_id: r.get(0)?, device_id: dev.clone(), action,
                    state: r.get(2)?, job_id, session_id: r.get(4)?, result,
                    error_code: r.get(6)?, created_at: r.get(7)?, updated_at: r.get(8)?,
                })
            })?;
            rows.collect()
        }).await?;
        let next = if rows.len() > cap {
            rows.truncate(cap);
            rows.last()
                .map(|r| format!("{}:{}", r.created_at, r.request_id))
        } else {
            None
        };
        let progress = self.progress_cache.read().expect("progress cache lock");
        for row in &mut rows {
            if row.state == "running" {
                if let Some(snapshot) = progress.get(&row.request_id) {
                    row.result = Some(snapshot.clone());
                }
            }
        }
        Ok((rows, next))
    }

    /// 将设备下载请求映射为 Web 端 `MusicDownloadJob` 视图格式（统一字段名与状态转换，M2 修复）。
    pub async fn list_download_jobs_for_web(
        &self,
        user_id: i64,
        device_id: &str,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, MusicRequestError> {
        let (rows, _) = self
            .list_requests(
                user_id,
                device_id,
                Some("music.download"),
                None,
                None,
                limit,
            )
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let res = r.result.unwrap_or_else(|| serde_json::json!({}));
            let state = match r.state.as_str() {
                "accepted" | "sent" => "queued",
                "running" => match res["state"].as_str() {
                    Some("paused") => "paused",
                    Some("waiting_network") => "waiting_network",
                    Some("queued") => "queued",
                    Some("resolving") => "resolving",
                    Some("verifying" | "committing") => "verifying",
                    _ => "downloading",
                },
                "succeeded" => "succeeded",
                other => other,
            };
            let target_path = res
                .get("saved_path")
                .or_else(|| res.get("final_path"))
                .or_else(|| res.get("file_path"))
                .and_then(|v| v.as_str()).filter(|path| !path.is_empty());
            // Only a completed transfer has published its destination.
            let saved_path = target_path.filter(|_| state == "succeeded");
            let parts = target_path.and_then(|path| path.rsplit_once(['/', '\\']));
            let filename = res
                .get("filename")
                .and_then(|v| v.as_str())
                .or_else(|| parts.map(|(_, name)| name))
                .unwrap_or("");
            let save_dir = res
                .get("save_dir")
                .and_then(|v| v.as_str())
                .or_else(|| parts.map(|(dir, _)| dir))
                .unwrap_or("");
            out.push(serde_json::json!({
                "job_id": r.job_id.unwrap_or_else(|| r.request_id.clone()),
                "request_id": r.request_id,
                "device_id": r.device_id,
                "track_id": res.get("track_id").and_then(|v| v.as_str()).unwrap_or(""),
                "title": res.get("title").and_then(|v| v.as_str()).unwrap_or("音乐下载任务"),
                "artist": res.get("artist").and_then(|v| v.as_str()).unwrap_or(""),
                "save_dir": save_dir,
                "filename": filename,
                "overwrite": res.get("overwrite").and_then(|v| v.as_bool()).unwrap_or(false),
                "requested_quality": res.get("requested_quality").or_else(|| res.get("quality")).and_then(|v| v.as_str()).unwrap_or("flac"),
                "actual_quality": res.get("actual_quality").and_then(|v| v.as_str()),
                "format": res.get("format").and_then(|v| v.as_str()),
                "include_lyric": res.get("include_lyric").and_then(|v| v.as_bool()).unwrap_or(true),
                "state": state,
                "received_bytes": res.get("received_bytes").or_else(|| res.get("offset_bytes")).or_else(||res.get("size_bytes")).and_then(|v| v.as_u64()).unwrap_or(0),
                "total_bytes": res.get("size_bytes").or_else(|| res.get("total_bytes")).and_then(|v| v.as_u64()),
                "saved_path": saved_path,
                "verified_sha256": res.get("verified_sha256").or_else(|| res.get("file_sha256")).or_else(|| res.get("sha256")).and_then(|v| v.as_str()),
                "lyric_warning": res.get("lyric_warning").and_then(|v| v.as_str()),
                "error_reason": r.error_code.as_deref().or_else(|| res["error_code"].as_str().filter(|s| s.starts_with("E_") && s.len() <= 80)),
                "updated_at": r.updated_at,
            }));
        }
        Ok(out)
    }

    fn notify(&self, request_id: &str, device_id: &str, state: &str) {
        let version = self
            .version_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.events
            .music_request_changed(request_id, device_id, state, version);
    }

    /// The generation changes and invalidation of pending requests are committed together.
    /// A reconnect never resends playback or file writes.
    pub(crate) fn interrupt_in_tx(
        tx: &rusqlite::Transaction<'_>,
        device: Option<&str>,
        now: i64,
    ) -> rusqlite::Result<()> {
        tx.execute(
            "UPDATE music_requests SET state='unknown', updated_at=?1, error_code='E_CONNECTION_LOST'
             WHERE (?2 IS NULL OR device_id=?2) AND state IN ('accepted','sent','running')",
            params![now, device],
        )?;
        Ok(())
    }

    pub(crate) async fn maintain(&self) -> Result<(), DbError> {
        let now = now_unix_ms();
        self.search_cache
            .write()
            .expect("search cache lock")
            .retain(|_, entry| entry.expires_at > now);
        let expired: Vec<(String, String)> = self
            .main
            .write(move |tx| {
                tx.execute(
                    "DELETE FROM music_requests WHERE expires_at<=?1
                 AND state IN ('succeeded','failed','cancelled','unknown')",
                    [now],
                )?;
                let mut stmt = tx.prepare(
                "UPDATE music_requests SET state='unknown', error_code='E_DEADLINE', updated_at=?1
                 WHERE state IN ('accepted','sent','running')
                   AND updated_at < ?1-CASE WHEN action IN ('music.download','download.resume') THEN ?2
                       WHEN action='music.play' THEN ?3 ELSE ?4 END
                   AND COALESCE(json_extract(result_json,'$.state'),'')<>'paused'
                 RETURNING request_id, device_id",
            )?;
                let rows =
                    stmt.query_map(params![now,gh_protocol::music_action_timeout_ms("music.download"),
                            gh_protocol::music_action_timeout_ms("music.play"),gh_protocol::music_action_timeout_ms("music.control")],
                            |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect()
            })
            .await?;
        for (request, device) in expired {
            self.notify(&request, &device, "unknown");
        }
        let active: std::collections::HashSet<String> = self
            .main
            .read(|conn| {
                let mut stmt =
                    conn.prepare("SELECT request_id FROM music_requests WHERE state='running'")?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                rows.collect()
            })
            .await?;
        self.progress_cache
            .write()
            .expect("progress cache lock")
            .retain(|id, _| active.contains(id));
        Ok(())
    }

    pub async fn handle_agent_event(
        &self,
        device_id: &str,
        generation: u64,
        msg_type: &MessageType,
        payload: &Value,
    ) -> Result<(), DbError> {
        let Some(request_id) = payload["request_id"].as_str() else {
            return Ok(());
        };
        let rid = request_id.to_owned();
        let dev = device_id.to_owned();
        let active: Option<(String, Option<String>, String)> = self.main.read(move |conn| {
            conn.query_row(
                "SELECT m.action, m.job_id, m.state FROM music_requests m JOIN devices d ON m.device_id=d.id
                 WHERE m.request_id=?1 AND m.device_id=?2 AND d.conn_gen=?3
                   AND m.state IN ('accepted','sent','running')",
                params![rid, dev, generation], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).optional()
        }).await?;
        let Some((action, job_id, state)) = active else {
            return Ok(());
        };
        if payload
            .get("job_id")
            .is_some_and(|id| !id.is_null() && id.as_str() != job_id.as_deref())
        {
            return Ok(());
        }
        let now = now_unix_ms();
        let sid = payload["session_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128 && !s.contains("://"))
            .map(str::to_owned);
        let rid = request_id.to_owned();
        let dev = device_id.to_owned();
        if matches!(
            msg_type,
            MessageType::MusicAccepted | MessageType::MusicProgress
        ) {
            let progress = if matches!(msg_type, MessageType::MusicProgress) {
                safe_result(
                    &action,
                    payload.get("progress").unwrap_or(payload),
                    job_id.as_deref(),
                )
            } else {
                None
            };
            if state != "running" {
                let updated = self.main.write(move |tx| {
                    tx.execute(
                        "UPDATE music_requests SET state='running', session_id=COALESCE(?1,session_id), updated_at=?2
                         WHERE request_id=?3 AND device_id=?4 AND state IN ('accepted','sent')
                           AND EXISTS(SELECT 1 FROM devices WHERE id=?4 AND conn_gen=?5)",
                        params![sid, now, rid, dev, generation],
                    )
                }).await?;
                if updated == 0 {
                    return Ok(());
                }
            } else if progress.is_none() {
                return Ok(());
            }
            if let Some(progress) = progress {
                let original = if action == "download.resume" {
                    let id = request_id.to_owned();
                    // A resume is active only once the device reports actual progress.
                    // Give the original job the resume timestamp so a newer pause/cancel wins.
                    let snapshot=progress.to_string();
                    self.main.write(move|tx|{
                        let original: Option<(String, i64, bool)> = tx.query_row(
                            "SELECT a.request_id,b.created_at,
                             a.state<>'running' OR COALESCE(json_extract(a.result_json,'$.state'),'')='paused'
                             FROM music_requests a JOIN music_requests b
                               ON a.device_id=b.device_id AND a.user_id=b.user_id AND a.job_id=b.job_id
                             JOIN devices d ON b.device_id=d.id
                             WHERE b.request_id=?1 AND b.action='download.resume' AND b.state='running'
                               AND d.conn_gen=?2 AND a.action='music.download'
                               AND a.state IN ('running','failed','unknown') AND a.updated_at<=b.created_at",
                            params![id,generation],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))
                        ).optional()?;
                        let Some((original,started,transition))=original else {return Ok(None)};
                        if transition {
                            tx.execute("UPDATE music_requests SET state='running',error_code=NULL,
                                updated_at=?1,result_json=?2 WHERE request_id=?3",
                                params![started,snapshot,original])?;
                        }
                        Ok(Some(original))
                    }).await?
                } else {
                    None
                };
                if let Some(id) = original {
                    self.progress_cache
                        .write()
                        .expect("progress cache lock")
                        .insert(id.clone(), progress.clone());
                    self.notify(&id, device_id, "running");
                }
                let mut cache = self.progress_cache.write().expect("progress cache lock");
                cache.insert(request_id.to_owned(), progress);
            }
            self.notify(request_id, device_id, "running");
            return Ok(());
        }
        if !matches!(msg_type, MessageType::MusicResult) {
            return Ok(());
        }

        let result = safe_result(&action, &payload["result"], job_id.as_deref()).or_else(|| {
            if payload["ok"]==true || !matches!(action.as_str(),"music.download"|"download.resume"){return None;}
            let mut last=self.progress_cache.read().expect("progress cache lock").get(request_id).cloned()?;
            last["state"]=json!("failed");
            Some(last)
        });
        let job_state = result.as_ref().and_then(|r| r["state"].as_str());
        let ok =
            payload["ok"] == true && result.is_some() && (action != "music.play" || sid.is_some());
        let download_state = match job_state {
            Some("completed" | "succeeded") => Some("succeeded"),
            Some("failed") => Some("failed"),
            Some("cancelled") => Some("cancelled"),
            Some(
                "queued" | "resolving" | "transferring" | "downloading" | "waiting_network"
                | "paused" | "verifying" | "committing",
            ) => Some("running"),
            _ => None,
        };
        let next = if !ok {
            "failed"
        } else if action == "music.download" {
            download_state.unwrap_or("unknown")
        } else if action.starts_with("download.") && (download_state.is_none()
            || (action == "download.pause" && job_state != Some("paused"))
            || (action == "download.cancel" && job_state != Some("cancelled"))
            || (action == "download.resume" && download_state == Some("failed"))) {
            "failed"
        } else {
            "succeeded"
        };
        let error = match next {
            "failed" => Some(
                payload["error_code"]
                    .as_str()
                    .filter(|s| {
                        s.starts_with("E_")
                            && s.len() <= 80
                            && s.bytes()
                                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                    })
                    .unwrap_or("E_MUSIC_RESOLVE_FAILED")
                    .to_owned(),
            ),
            "unknown" => Some("E_DOWNLOAD_UNCONFIRMED".to_owned()),
            _ => None,
        };
        let is_search = action == "music.search";
        let failed_transfer = matches!(action.as_str(),"music.download"|"download.resume")
            && job_state==Some("failed");
        let persisted = if is_search || (!ok && !failed_transfer) {
            None
        } else {
            result.as_ref().map(Value::to_string)
        };
        // An unsuccessful control can still report a valid final job state (e.g. pause after commit).
        let reconcile = action.starts_with("download.") && (ok || failed_transfer) && download_state.is_some();
        let (updated, original) = self.main.write(move |tx| {
            let updated = tx.execute(
                "UPDATE music_requests SET state=?1, session_id=COALESCE(?2,session_id),
                    result_json=?3, error_code=?4, updated_at=?5
                 WHERE request_id=?6 AND device_id=?7 AND state IN ('accepted','sent','running')
                   AND EXISTS(SELECT 1 FROM devices WHERE id=?7 AND conn_gen=?8)",
                params![next, sid, persisted, error, now, rid, dev, generation],
            )?;
            if updated == 0 { return Ok((false, None)) }
            tx.execute(
                "INSERT INTO audit_logs(user_id,device_id,action,detail_json,created_at)
                 SELECT user_id,device_id,action,?1,?2 FROM music_requests WHERE request_id=?3",
                params![json!({"request_id":rid,"state":next}).to_string(), now, rid],
            )?;
            let mut original: Option<String> = None;
            if reconcile {
                // A control request finishes independently of the original download.
                original = tx.query_row(
                    "UPDATE music_requests SET state=?1,
                       result_json=json_patch(COALESCE(result_json,'{}'),?2),
                       updated_at=?3, error_code=CASE WHEN ?1='failed' THEN 'E_MUSIC_DOWNLOAD_FAILED' END
                     WHERE user_id=(SELECT user_id FROM music_requests WHERE request_id=?4)
                       AND device_id=?5 AND job_id=?6 AND action='music.download'
                       AND (state IN ('accepted','sent','running','unknown')
                            OR (state='failed' AND (SELECT action FROM music_requests WHERE request_id=?4)='download.resume'))
                       AND updated_at <= (SELECT created_at FROM music_requests WHERE request_id=?4)
                     RETURNING request_id",
                    params![download_state, persisted, now, rid, dev, job_id], |r| r.get(0),
                ).optional()?;
            }
            Ok((true, original))
        }).await?;
        if updated {
            if is_search && ok {
                if let Some(result) = result {
                    let mut cache = self.search_cache.write().expect("search cache lock");
                    if cache.len() >= 200 {
                        if let Some(old) = cache
                            .iter()
                            .min_by_key(|(_, v)| v.expires_at)
                            .map(|(k, _)| k.clone())
                        {
                            cache.remove(&old);
                        }
                    }
                    cache.insert(
                        request_id.to_owned(),
                        EphemeralSearchEntry {
                            result,
                            expires_at: now + SEARCH_CACHE_TTL_MS,
                        },
                    );
                }
            }
            self.progress_cache
                .write()
                .expect("progress cache lock")
                .remove(request_id);
            self.notify(request_id, device_id, next);
            if let (Some(original), Some(status)) = (original, download_state) {
                self.progress_cache
                    .write()
                    .expect("progress cache lock")
                    .remove(&original);
                self.notify(&original, device_id, status);
            }
        }
        Ok(())
    }
}
