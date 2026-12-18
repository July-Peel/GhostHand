//! 2.0 Web Music Request orchestration (`music_requests`, Stage 3 D07.2 & D07.3).
//!
//! Enforces:
//! - Idempotency key + normalized `request_hash` (same key + different params => 409).
//! - Short-term in-memory search cache (5 min TTL, expired => 410 Gone, never persists raw URLs/tokens).
//! - Strict separation of `request_id`, `job_id`, and `session_id`; terminal states immutable.

use std::collections::HashMap;
use std::sync::RwLock;

use gh_protocol::{new_id, now_unix_ms, sha256_hex, MessageType};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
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

    pub async fn create_or_get_idempotent(
        &self,
        user_id: i64,
        device_id: &str,
        idempotency_key: &str,
        action: &str,
        args: &serde_json::Value,
        options: Option<&serde_json::Value>,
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
            args.get("job_id").and_then(|v| v.as_str()).map(str::to_owned)
        };

        let dev = device_id.to_owned();
        let ikey_owned = ikey.to_owned();
        let action_owned = action.to_owned();
        let hash_owned = canonical_hash.clone();

        let res = self
            .main
            .write_result(move |tx| -> Result<(MusicRequestDto, bool), MusicRequestError> {
                let existing: Option<(String, String, String, String, Option<String>, Option<String>, Option<String>, Option<String>, i64, i64)> = tx
                    .query_row(
                        "SELECT request_id, request_hash, action, state, job_id, session_id,
                                result_json, error_code, created_at, updated_at
                         FROM music_requests
                         WHERE user_id = ?1 AND device_id = ?2 AND idempotency_key = ?3",
                        params![user_id, dev, ikey_owned],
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
                                r.get(8)?,
                                r.get(9)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(DbError::Sqlite)?;

                if let Some((rid, rhash, act, st, jid, sid, rjson, ecode, cat, uat)) = existing {
                    if rhash != hash_owned {
                        return Err(MusicRequestError::IdempotencyConflict);
                    }
                    let result = rjson.and_then(|s| serde_json::from_str(&s).ok());
                    return Ok((
                        MusicRequestDto {
                            request_id: rid,
                            device_id: dev,
                            action: act,
                            state: st,
                            job_id: jid,
                            session_id: sid,
                            result,
                            error_code: ecode,
                            created_at: cat,
                            updated_at: uat,
                        },
                        false,
                    ));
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
                        hash_owned,
                        action_owned,
                        job_id,
                        now,
                        expires_at
                    ],
                )
                .map_err(DbError::Sqlite)?;

                Ok((
                    MusicRequestDto {
                        request_id: req_id,
                        device_id: dev,
                        action: action_owned,
                        state: "accepted".to_owned(),
                        job_id,
                        session_id: None,
                        result: None,
                        error_code: None,
                        created_at: now,
                        updated_at: now,
                    },
                    true,
                ))
            })
            .await?;

        res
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

        let Some((action, state, job_id, session_id, result_json, error_code, created_at, updated_at)) = row else {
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
        limit: usize,
    ) -> Result<Vec<MusicRequestDto>, MusicRequestError> {
        let cap = limit.clamp(1, 50) as i64;
        let dev = device_id.to_owned();
        let act = action_filter.map(str::to_owned);
        let rows = self
            .main
            .read(move |conn| {
                let mut list = Vec::new();
                if let Some(a) = act {
                    let mut stmt = conn.prepare(
                        "SELECT request_id, action, state, job_id, session_id, result_json, error_code, created_at, updated_at
                         FROM music_requests
                         WHERE user_id = ?1 AND device_id = ?2 AND action = ?3
                         ORDER BY updated_at DESC LIMIT ?4",
                    )?;
                    let mapped = stmt.query_map(params![user_id, dev, a, cap], |r| {
                        let rjson: Option<String> = r.get(5)?;
                        Ok(MusicRequestDto {
                            request_id: r.get(0)?,
                            device_id: dev.clone(),
                            action: r.get(1)?,
                            state: r.get(2)?,
                            job_id: r.get(3)?,
                            session_id: r.get(4)?,
                            result: rjson.and_then(|s| serde_json::from_str(&s).ok()),
                            error_code: r.get(6)?,
                            created_at: r.get(7)?,
                            updated_at: r.get(8)?,
                        })
                    })?;
                    for item in mapped {
                        list.push(item?);
                    }
                } else {
                    let mut stmt = conn.prepare(
                        "SELECT request_id, action, state, job_id, session_id, result_json, error_code, created_at, updated_at
                         FROM music_requests
                         WHERE user_id = ?1 AND device_id = ?2
                         ORDER BY updated_at DESC LIMIT ?3",
                    )?;
                    let mapped = stmt.query_map(params![user_id, dev, cap], |r| {
                        let rjson: Option<String> = r.get(5)?;
                        Ok(MusicRequestDto {
                            request_id: r.get(0)?,
                            device_id: dev.clone(),
                            action: r.get(1)?,
                            state: r.get(2)?,
                            job_id: r.get(3)?,
                            session_id: r.get(4)?,
                            result: rjson.and_then(|s| serde_json::from_str(&s).ok()),
                            error_code: r.get(6)?,
                            created_at: r.get(7)?,
                            updated_at: r.get(8)?,
                        })
                    })?;
                    for item in mapped {
                        list.push(item?);
                    }
                }
                Ok(list)
            })
            .await?;
        Ok(rows)
    }

    /// 将设备下载请求映射为 Web 端 `MusicDownloadJob` 视图格式（统一字段名与状态转换，M2 修复）。
    pub async fn list_download_jobs_for_web(
        &self,
        user_id: i64,
        device_id: &str,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, MusicRequestError> {
        let rows = self
            .list_requests(user_id, device_id, Some("music.download"), limit)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let res = r.result.unwrap_or_else(|| serde_json::json!({}));
            let state = match r.state.as_str() {
                "accepted" | "sent" => "queued",
                "running" => "downloading",
                "succeeded" => "succeeded",
                other => other,
            };
            let saved_path = res
                .get("saved_path")
                .or_else(|| res.get("final_path"))
                .or_else(|| res.get("file_path"))
                .and_then(|v| v.as_str());
            let filename = res
                .get("filename")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    saved_path.and_then(|p| std::path::Path::new(p).file_name().and_then(|n| n.to_str()))
                })
                .unwrap_or("");
            let save_dir = res
                .get("save_dir")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    saved_path.and_then(|p| std::path::Path::new(p).parent().and_then(|d| d.to_str()))
                })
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
                "requested_quality": res.get("requested_quality").and_then(|v| v.as_str()).unwrap_or("flac"),
                "actual_quality": res.get("actual_quality").and_then(|v| v.as_str()),
                "format": res.get("format").and_then(|v| v.as_str()),
                "include_lyric": res.get("include_lyric").and_then(|v| v.as_bool()).unwrap_or(true),
                "state": state,
                "received_bytes": res.get("received_bytes").or_else(|| res.get("offset_bytes")).and_then(|v| v.as_u64()).unwrap_or(0),
                "total_bytes": res.get("size_bytes").or_else(|| res.get("total_bytes")).and_then(|v| v.as_u64()),
                "saved_path": saved_path,
                "verified_sha256": res.get("verified_sha256").or_else(|| res.get("sha256")).and_then(|v| v.as_str()),
                "lyric_warning": res.get("lyric_warning").and_then(|v| v.as_str()),
                "error_reason": res.get("error_reason").and_then(|v| v.as_str()).or(r.error_code.as_deref()),
                "updated_at": r.updated_at,
            }));
        }
        Ok(out)
    }

    /// Process `music.accepted`, `music.progress`, and `music.result` from Core (Stage 3 D07.2).
    /// Terminal states (`succeeded`, `failed`, `cancelled`) are never overwritten by late progress.
    pub async fn handle_agent_event(
        &self,
        device_id: &str,
        msg_type: &MessageType,
        payload: &serde_json::Value,
    ) -> Result<(), DbError> {
        let Some(request_id) = payload.get("request_id").and_then(|v| v.as_str()) else {
            return Ok(());
        };
        let now = now_unix_ms();

        match msg_type {
            MessageType::MusicAccepted => {
                let rid = request_id.to_owned();
                let dev = device_id.to_owned();
                let jid = payload.get("job_id").and_then(|v| v.as_str()).map(str::to_owned);
                let sid = payload.get("session_id").and_then(|v| v.as_str()).map(str::to_owned);
                let updated = self
                    .main
                    .write(move |tx| {
                        let n = tx.execute(
                            "UPDATE music_requests
                             SET state = 'running',
                                 job_id = COALESCE(?1, job_id),
                                 session_id = COALESCE(?2, session_id),
                                 updated_at = ?3
                             WHERE request_id = ?4 AND device_id = ?5
                               AND state IN ('accepted', 'sent')",
                            params![jid, sid, now, rid, dev],
                        )?;
                        Ok(n)
                    })
                    .await?;
                // 仅在合法状态迁移真实生效时发通知（M2 修复）。
                if updated > 0 {
                    let ver = self.version_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.events.music_request_changed(request_id, device_id, "running", ver);
                }
            }
            MessageType::MusicProgress => {
                // 核验请求仍处于非终态后再更新内存进度并推送 SSE，防止完成后迟到进度覆写页面（M2 修复）。
                let rid = request_id.to_owned();
                let dev = device_id.to_owned();
                let active: bool = self
                    .main
                    .read(move |conn| {
                        conn.query_row(
                            "SELECT EXISTS(
                                SELECT 1 FROM music_requests
                                WHERE request_id = ?1 AND device_id = ?2
                                  AND state IN ('accepted', 'sent', 'running')
                             )",
                            params![rid, dev],
                            |r| r.get::<_, i64>(0),
                        )
                        .map(|v| v != 0)
                    })
                    .await?;
                if active {
                    self.progress_cache
                        .write()
                        .expect("progress cache lock")
                        .insert(request_id.to_owned(), payload.clone());
                    let ver = self.version_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.events.music_request_changed(request_id, device_id, "running", ver);
                }
            }
            MessageType::MusicResult => {
                // 严格校验 ok == Some(true) 且携带非空结果，缺 ok 一律判失败，杜绝空成功（M1 修复）。
                let raw_result = payload.get("result").filter(|v| !v.is_null()).cloned();
                let ok = payload.get("ok").and_then(|v| v.as_bool()) == Some(true)
                    && raw_result.is_some();
                let next_state = if ok { "succeeded" } else { "failed" };
                let err_code = payload
                    .get("error_code")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                    .or_else(|| if !ok { Some("E_MUSIC_RESOLVE_FAILED".into()) } else { None });
                let sid = payload.get("session_id").and_then(|v| v.as_str()).map(str::to_owned);
                let jid = payload.get("job_id").and_then(|v| v.as_str()).map(str::to_owned);

                let rid = request_id.to_owned();
                let dev = device_id.to_owned();
                let action_opt: Option<String> = self
                    .main
                    .read({
                        let r = rid.clone();
                        let d = dev.clone();
                        move |conn| {
                            conn.query_row(
                                "SELECT action FROM music_requests WHERE request_id = ?1 AND device_id = ?2",
                                params![r, d],
                                |row| row.get(0),
                            )
                            .optional()
                        }
                    })
                    .await?;

                let persisted_json = if action_opt.as_deref() == Some("music.search") {
                    if ok {
                        if let Some(res_val) = raw_result {
                            self.search_cache.write().expect("search cache lock").insert(
                                request_id.to_owned(),
                                EphemeralSearchEntry {
                                    result: res_val,
                                    expires_at: now + SEARCH_CACHE_TTL_MS,
                                },
                            );
                        }
                    }
                    None
                } else {
                    raw_result.map(|v| v.to_string())
                };

                self.progress_cache
                    .write()
                    .expect("progress cache lock")
                    .remove(request_id);

                let st_owned = next_state.to_owned();
                let updated = self
                    .main
                    .write(move |tx| {
                        let n = tx.execute(
                            "UPDATE music_requests
                             SET state = ?1,
                                 job_id = COALESCE(?2, job_id),
                                 session_id = COALESCE(?3, session_id),
                                 result_json = ?4,
                                 error_code = ?5,
                                 updated_at = ?6
                             WHERE request_id = ?7 AND device_id = ?8
                               AND state NOT IN ('succeeded', 'failed', 'cancelled')",
                            params![st_owned, jid, sid, persisted_json, err_code, now, rid, dev],
                        )?;
                        Ok(n)
                    })
                    .await?;
                // 仅当终态变更真实落库时才广播 SSE（M2 修复）。
                if updated > 0 {
                    let ver = self.version_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.events.music_request_changed(request_id, device_id, next_state, ver);
                }
            }
            _ => {}
        }
        Ok(())
    }
}
