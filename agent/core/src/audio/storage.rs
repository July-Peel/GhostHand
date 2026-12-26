//! Core `audio-jobs.db` SQLite v1 persistent download job store (Stage 4 M07).
//!
//! - Independently migrated from `user_version = 0` to `1` in a transaction (`001_jobs.sql`).
//! - Refuses unknown higher schema versions gracefully (disables download module with warning).
//! - Every active attempt update enforces `WHERE job_id = ? AND attempt_id = ?` (affected == 0 => stale attempt).
//! - Never persists signed upstream URLs, cookies, or script credentials.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gh_protocol::now_unix_ms;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const AUDIO_JOBS_V1_SQL: &str = include_str!("../../migrations/audio/001_jobs.sql");
pub const AUDIO_JOBS_TARGET_VERSION: i32 = 1;

#[derive(Debug, Error)]
pub enum AudioStorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported audio-jobs.db schema version {0} (module disabled safely)")]
    UnsupportedSchemaVersion(i32),
    #[error("request_id conflict with mismatched request_hash")]
    RequestHashConflict,
    #[error("stale attempt_id (no rows updated)")]
    StaleAttempt,
    #[error("target final_path is locked by another active download")]
    TargetPathLocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioJobRecord {
    pub job_id: String,
    pub request_id: String,
    pub request_hash: String,
    pub scope_id: String,
    pub track_id: String,
    pub recording_json: String,
    pub options_json: String,
    pub source_hash: Option<String>,
    pub quality: String,
    pub state: String,
    pub attempt_id: Option<String>,
    pub offset_bytes: u64,
    pub total_bytes: Option<u64>,
    pub resource_tag: Option<String>,
    pub part_path: Option<String>,
    pub final_path: String,
    pub file_sha256: Option<String>,
    pub error_code: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone)]
pub struct AudioJobStore {
    conn: Arc<Mutex<Connection>>,
    changes: tokio::sync::watch::Sender<()>,
    target_locks: Arc<Mutex<HashSet<String>>>,
}

impl AudioJobStore {
    /// Open and migrate `audio-jobs.db` (v0 -> v1). Fails with `UnsupportedSchemaVersion` on > 1.
    pub fn open(db_path: &Path) -> Result<Self, AudioStorageError> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(db_path)?;
        // Do not change the journal mode of a database written by a newer Core.
        let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if !(0..=AUDIO_JOBS_TARGET_VERSION).contains(&version) {
            return Err(AudioStorageError::UnsupportedSchemaVersion(version));
        }
        let _: String = conn.query_row("PRAGMA journal_mode = WAL;", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;")?;

        let tx = conn.transaction()?;
        let ver: i32 = tx.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
        match ver {
            0 => {
                tx.execute_batch(AUDIO_JOBS_V1_SQL)?;
            }
            v if v == AUDIO_JOBS_TARGET_VERSION => {}
            other => {
                return Err(AudioStorageError::UnsupportedSchemaVersion(other));
            }
        }
        tx.commit()?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            changes: tokio::sync::watch::channel(()).0,
            target_locks: Arc::new(Mutex::new(HashSet::new())),
        })
    }

    /// Acquire a platform-normalized exclusive target path lock for parallel downloads.
    pub fn try_lock_target_path(
        &self,
        final_path: &Path,
    ) -> Result<TargetPathGuard, AudioStorageError> {
        let key = normalize_lock_key(final_path);
        let mut locks = self.target_locks.lock().expect("target path lock");
        if !locks.insert(key.clone()) {
            return Err(AudioStorageError::TargetPathLocked);
        }
        Ok(TargetPathGuard {
            key,
            locks: Arc::clone(&self.target_locks),
        })
    }

    /// Create a new job or return an existing idempotent job for `request_id` (rejecting hash mismatch).
    pub fn create_or_get(
        &self,
        job: &AudioJobRecord,
    ) -> Result<(AudioJobRecord, bool), AudioStorageError> {
        let conn = self.conn.lock().expect("audio jobs db lock");
        let existing = Self::query_by_request_id(&conn, &job.request_id)?;
        if let Some(ex) = existing {
            if ex.request_hash != job.request_hash {
                return Err(AudioStorageError::RequestHashConflict);
            }
            return Ok((ex, false));
        }
        conn.execute(
            "INSERT INTO audio_jobs(
                job_id, request_id, request_hash, scope_id, track_id,
                recording_json, options_json, source_hash, quality, state,
                attempt_id, offset_bytes, total_bytes, resource_tag,
                part_path, final_path, file_sha256, error_code, created_at, updated_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
            params![
                job.job_id,
                job.request_id,
                job.request_hash,
                job.scope_id,
                job.track_id,
                job.recording_json,
                job.options_json,
                job.source_hash,
                job.quality,
                job.state,
                job.attempt_id,
                job.offset_bytes as i64,
                job.total_bytes.map(|v| v as i64),
                job.resource_tag,
                job.part_path,
                job.final_path,
                job.file_sha256,
                job.error_code,
                job.created_at,
                job.updated_at,
            ],
        )?;
        Ok((job.clone(), true))
    }

    pub fn get_job(&self, job_id: &str) -> Result<Option<AudioJobRecord>, AudioStorageError> {
        let conn = self.conn.lock().expect("audio jobs db lock");
        conn.query_row(
            "SELECT job_id, request_id, request_hash, scope_id, track_id,
                    recording_json, options_json, source_hash, quality, state,
                    attempt_id, offset_bytes, total_bytes, resource_tag,
                    part_path, final_path, file_sha256, error_code, created_at, updated_at
             FROM audio_jobs WHERE job_id = ?1",
            params![job_id],
            map_job_row,
        )
        .optional()
        .map_err(AudioStorageError::Sqlite)
    }

    pub fn list_jobs(&self, limit: usize) -> Result<Vec<AudioJobRecord>, AudioStorageError> {
        let conn = self.conn.lock().expect("audio jobs db lock");
        let mut stmt = conn.prepare(
            "SELECT job_id, request_id, request_hash, scope_id, track_id,
                    recording_json, options_json, source_hash, quality, state,
                    attempt_id, offset_bytes, total_bytes, resource_tag,
                    part_path, final_path, file_sha256, error_code, created_at, updated_at
             FROM audio_jobs ORDER BY updated_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit.clamp(1, 100) as i64], map_job_row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Start a new attempt by assigning a fresh `attempt_id` (invalidating all prior callbacks).
    pub fn claim_resolution(
        &self,
        id: &str,
        previous: &str,
        attempt: &str,
    ) -> Result<bool, AudioStorageError> {
        let db = self.conn.lock().expect("audio jobs db lock");
        Ok(db.execute(
            "UPDATE audio_jobs SET attempt_id=?1,state='resolving',updated_at=?2,error_code=NULL
            WHERE job_id=?3 AND state=?4 AND state IN ('queued','paused','failed','waiting_network')",
            params![attempt, now_unix_ms(), id, previous],
        )? == 1)
    }

    /// Move an attempt interrupted by transient network outage into `waiting_network`,
    /// preserving `.part` offset/ETag metadata so future resume continues cleanly (Stage 4 M06).
    pub fn mark_waiting_network(
        &self,
        id: &str,
        attempt: &str,
        code: &str,
    ) -> Result<bool, AudioStorageError> {
        let db = self.conn.lock().expect("audio jobs db lock");
        let changed = db.execute(
            "UPDATE audio_jobs SET state='waiting_network', attempt_id=NULL, error_code=?1, updated_at=?2
             WHERE job_id=?3 AND attempt_id=?4 AND state IN ('resolving','transferring','verifying')",
            params![code, now_unix_ms(), id, attempt],
        )?;
        if changed > 0 {
            self.changes.send_replace(());
        }
        Ok(changed == 1)
    }

    // A source retry owns the original attempt. Never revive a paused job or a completed publish.
    pub(super) fn retry_resolution(&self,id:&str,attempt:&str) -> Result<bool,AudioStorageError>{
        let db=self.conn.lock().expect("audio jobs db lock");
        Ok(db.execute("UPDATE audio_jobs SET state='resolving',updated_at=?1
            WHERE job_id=?2 AND attempt_id=?3 AND state='transferring'",
            params![now_unix_ms(),id,attempt])? == 1)
    }

    pub fn ready_to_transfer(
        &self,
        id: &str,
        attempt: &str,
        path: &Path,
    ) -> Result<bool, AudioStorageError> {
        self.bind_transfer(id, attempt, path, None)
    }

    pub(super) fn bind_transfer(
        &self,
        id: &str,
        attempt: &str,
        path: &Path,
        identity: Option<&str>,
    ) -> Result<bool, AudioStorageError> {
        let db = self.conn.lock().expect("audio jobs db lock");
        // SQLite evaluates every SET expression against the old row.
        Ok(db.execute(
            "UPDATE audio_jobs SET final_path=?1, updated_at=?2, source_hash=?5, file_sha256=NULL,
                offset_bytes=CASE WHEN final_path=?1 AND source_hash=?5 THEN offset_bytes ELSE 0 END,
                total_bytes=CASE WHEN final_path=?1 AND source_hash=?5 THEN total_bytes END,
                resource_tag=CASE WHEN final_path=?1 AND source_hash=?5 THEN resource_tag END,
                part_path=CASE WHEN final_path=?1 THEN part_path END
             WHERE job_id=?3 AND attempt_id=?4 AND state='resolving'",
            params![path.to_string_lossy(), now_unix_ms(), id, attempt, identity],
        )? == 1)
    }

    /// Persist the verified container and checksum together before publishing the file.
    pub(super) fn commit_transfer(
        &self,
        id: &str,
        attempt: &str,
        path: &Path,
        bytes: u64,
        etag: Option<&str>,
        sha256: &str,
    ) -> Result<(), AudioStorageError> {
        let db = self.conn.lock().expect("audio jobs db lock");
        if db.execute(
            "UPDATE audio_jobs SET state='committing',final_path=?1,offset_bytes=?2,
                total_bytes=?2,resource_tag=?3,file_sha256=?4,updated_at=?5
                WHERE job_id=?6 AND attempt_id=?7 AND state IN ('transferring','verifying')",
            params![
                path.to_string_lossy(),
                bytes as i64,
                etag,
                sha256,
                now_unix_ms(),
                id,
                attempt
            ],
        )? != 1
        {
            return Err(AudioStorageError::StaleAttempt);
        }
        Ok(())
    }

    pub(super) async fn interrupted(&self, id: &str, attempt: &str) {
        let mut changes = self.changes.subscribe();
        loop {
            let active = self.get_job(id).ok().flatten().is_some_and(|job| {
                job.attempt_id.as_deref() == Some(attempt)
                    && matches!(
                        job.state.as_str(),
                        "resolving" | "transferring" | "verifying"
                    )
            });
            if !active || changes.changed().await.is_err() {
                return;
            }
        }
    }

    pub fn fail_resolution(
        &self,
        id: &str,
        attempt: &str,
        code: &str,
    ) -> Result<(), AudioStorageError> {
        let db = self.conn.lock().expect("audio jobs db lock");
        db.execute("UPDATE audio_jobs SET state='failed',error_code=?1,updated_at=?2 WHERE job_id=?3 AND attempt_id=?4
            AND state IN ('resolving','transferring','verifying')",params![code,now_unix_ms(),id,attempt])?;
        Ok(())
    }

    pub fn begin_attempt(
        &self,
        job_id: &str,
        attempt_id: &str,
        next_state: &str,
        part_path: Option<&str>,
    ) -> Result<bool, AudioStorageError> {
        let conn = self.conn.lock().expect("audio jobs db lock");
        let now = now_unix_ms();
        let n = conn.execute(
            "UPDATE audio_jobs
             SET state = ?1, attempt_id = ?2, part_path = COALESCE(?3, part_path),
                 error_code = NULL, updated_at = ?4
             WHERE job_id = ?5 AND (state='queued' OR (state='resolving' AND attempt_id=?2))",
            params![next_state, attempt_id, part_path, now, job_id],
        )?;
        Ok(n > 0)
    }

    /// Attempt-scoped CAS update (`WHERE job_id = ? AND attempt_id = ?`).
    /// Returns `Err(StaleAttempt)` if a newer attempt or pause/cancel has superseded this attempt.
    #[allow(clippy::too_many_arguments)]
    pub fn update_attempt_progress(
        &self,
        job_id: &str,
        attempt_id: &str,
        state: &str,
        offset_bytes: u64,
        total_bytes: Option<u64>,
        resource_tag: Option<&str>,
        file_sha256: Option<&str>,
        error_code: Option<&str>,
    ) -> Result<(), AudioStorageError> {
        let conn = self.conn.lock().expect("audio jobs db lock");
        let now = now_unix_ms();
        let changed = conn.execute(
            "UPDATE audio_jobs
             SET state = ?1,
                 offset_bytes = ?2,
                 total_bytes = ?3,
                 resource_tag = ?4,
                 file_sha256 = COALESCE(?5, file_sha256),
                 error_code = ?6,
                 updated_at = ?7
             WHERE job_id = ?8 AND attempt_id = ?9
                AND state IN ('transferring','verifying','committing')
                AND (state != 'committing' OR ?1 IN ('completed','failed'))",
            params![
                state,
                offset_bytes as i64,
                total_bytes.map(|v| v as i64),
                resource_tag,
                file_sha256,
                error_code,
                now,
                job_id,
                attempt_id,
            ],
        )?;
        if changed == 0 {
            return Err(AudioStorageError::StaleAttempt);
        }
        Ok(())
    }

    /// Transition a job to `paused` or `cancelled`, clearing `attempt_id` so any in-flight worker
    /// sees `StaleAttempt` on its next write.
    pub fn transition_control(
        &self,
        job_id: &str,
        target_state: &str,
    ) -> Result<Option<AudioJobRecord>, AudioStorageError> {
        let conn = self.conn.lock().expect("audio jobs db lock");
        let now = now_unix_ms();
        conn.execute(
            "UPDATE audio_jobs
             SET state = ?1, attempt_id = NULL, updated_at = ?2
             WHERE job_id = ?3 AND state NOT IN ('completed', 'cancelled','committing')",
            params![target_state, now, job_id],
        )?;
        self.changes.send_replace(());
        drop(conn);
        self.get_job(job_id)
    }

    /// Reconcile interrupted jobs on process restart (Stage 4 M06/M07):
    /// - If a `committing` job's `final_path` already exists with matching `file_sha256`, mark `completed`.
    /// - Otherwise downgrade transient `resolving`/`transferring`/`verifying`/`committing` to `paused`.
    pub fn recover_on_startup(&self) -> Result<usize, AudioStorageError> {
        let jobs = {
            let db = self.conn.lock().expect("audio jobs db lock");
            let mut query=db.prepare("SELECT job_id,request_id,request_hash,scope_id,track_id,
                recording_json,options_json,source_hash,quality,state,attempt_id,offset_bytes,total_bytes,
                resource_tag,part_path,final_path,file_sha256,error_code,created_at,updated_at
                FROM audio_jobs WHERE state IN ('queued','resolving','transferring','verifying','committing')")?;
            let rows = query.query_map([], map_job_row)?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut recovered = 0usize;
        let now = now_unix_ms();
        for job in jobs {
            if matches!(
                job.state.as_str(),
                "queued" | "resolving" | "transferring" | "verifying" | "committing"
            ) {
                let already_committed = job.state == "committing"
                    && job.file_sha256.as_ref().is_some_and(|expected| {
                        let p = PathBuf::from(&job.final_path);
                        if p.ancestors().any(Path::is_symlink) || !p.is_file() {
                            return false;
                        }
                        use sha2::{Digest, Sha256};
                        let Ok(mut file) = fs::File::open(&p) else {
                            return false;
                        };
                        let mut hash = Sha256::new();
                        std::io::copy(&mut file, &mut hash).ok() == Some(job.offset_bytes)
                            && hex::encode(hash.finalize()) == *expected
                    });
                let next_state = if already_committed {
                    "completed"
                } else {
                    "paused"
                };
                let conn = self.conn.lock().expect("audio jobs db lock");
                recovered += conn.execute(
                    "UPDATE audio_jobs SET state=?1, attempt_id=NULL, updated_at=?2
                     WHERE job_id=?3 AND state=?4 AND attempt_id IS ?5 AND updated_at=?6",
                    params![
                        next_state,
                        now,
                        job.job_id,
                        job.state,
                        job.attempt_id,
                        job.updated_at
                    ],
                )?;
            }
        }
        Ok(recovered)
    }

    fn query_by_request_id(
        conn: &Connection,
        request_id: &str,
    ) -> Result<Option<AudioJobRecord>, rusqlite::Error> {
        conn.query_row(
            "SELECT job_id, request_id, request_hash, scope_id, track_id,
                    recording_json, options_json, source_hash, quality, state,
                    attempt_id, offset_bytes, total_bytes, resource_tag,
                    part_path, final_path, file_sha256, error_code, created_at, updated_at
             FROM audio_jobs WHERE request_id = ?1",
            params![request_id],
            map_job_row,
        )
        .optional()
    }
}

pub struct TargetPathGuard {
    key: String,
    locks: Arc<Mutex<HashSet<String>>>,
}

impl Drop for TargetPathGuard {
    fn drop(&mut self) {
        self.locks
            .lock()
            .expect("target path lock")
            .remove(&self.key);
    }
}

fn normalize_lock_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if cfg!(target_os = "windows") {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn map_job_row(r: &rusqlite::Row<'_>) -> Result<AudioJobRecord, rusqlite::Error> {
    Ok(AudioJobRecord {
        job_id: r.get(0)?,
        request_id: r.get(1)?,
        request_hash: r.get(2)?,
        scope_id: r.get(3)?,
        track_id: r.get(4)?,
        recording_json: r.get(5)?,
        options_json: r.get(6)?,
        source_hash: r.get(7)?,
        quality: r.get(8)?,
        state: r.get(9)?,
        attempt_id: r.get(10)?,
        offset_bytes: r.get::<_, i64>(11)?.max(0) as u64,
        total_bytes: r.get::<_, Option<i64>>(12)?.map(|v| v.max(0) as u64),
        resource_tag: r.get(13)?,
        part_path: r.get(14)?,
        final_path: r.get(15)?,
        file_sha256: r.get(16)?,
        error_code: r.get(17)?,
        created_at: r.get(18)?,
        updated_at: r.get(19)?,
    })
}
