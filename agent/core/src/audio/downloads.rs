//! Device-side persistent download engine (Stage 4 M06, M07 & M-T05):
//! - Max 2 concurrent downloads (playback takes priority).
//! - Unique `.part` temp file in the final target directory.
//! - Strong ETag + total length verification before Range/If-Range resume; safe rebuild on mismatch.
//! - Streaming SHA-256 across resume boundaries, atomic commit (`committing` -> rename -> `completed`),
//!   non-overwrite by default (never clobbering existing user files unless `overwrite = true`).
//! - Independent `.lrc` lyric sidecar write (lyric failure never fails audio completion).

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gh_music::{verify_audio_integrity, QualityTier};
use gh_protocol::{new_id, now_unix_ms, sha256_hex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Semaphore;

use crate::audio::storage::{AudioJobRecord, AudioJobStore, AudioStorageError};

pub const MAX_CONCURRENT_DOWNLOADS: usize = 2;

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("E_MUSIC_DOWNLOAD_FAILED: 目标文件已存在且未开启覆盖（overwrite=false）")]
    FileExists,
    #[error("E_MUSIC_DOWNLOAD_FAILED: 路径非法或越界")]
    UnsafePath,
    #[error("E_MUSIC_DOWNLOAD_FAILED: 音频完整性校验失败：{0}")]
    IntegrityFailed(String),
    #[error("E_MUSIC_DOWNLOAD_FAILED: 尝试已被暂停或取消")]
    StaleOrCancelled,
    #[error("存储错误：{0}")]
    Storage(#[from] AudioStorageError),
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadOutcome {
    pub job_id: String,
    pub request_id: String,
    pub state: String,
    pub file_path: String,
    pub final_path: String,
    pub lyric_path: Option<String>,
    pub sha256: String,
    pub size_bytes: u64,
    pub format: String,
    pub requested_quality: String,
    pub actual_quality: String,
}

#[derive(Clone)]
pub struct DownloadManager {
    store: AudioJobStore,
    slots: Arc<Semaphore>,
}

impl DownloadManager {
    pub fn new(store: AudioJobStore) -> Self {
        Self {
            store,
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS)),
        }
    }

    pub fn store(&self) -> &AudioJobStore {
        &self.store
    }

    /// Decide whether an interrupted `.part` file may safely issue an HTTP `Range` resume or must
    /// be safely rebuilt from byte 0 (Stage 4 M06: strong ETag + matching total length required).
    pub fn can_resume_safely(
        saved_tag: Option<&str>,
        new_tag: Option<&str>,
        saved_total: Option<u64>,
        new_total: Option<u64>,
        existing_offset: u64,
    ) -> bool {
        if existing_offset == 0 {
            return false;
        }
        let strong_match = match (saved_tag, new_tag) {
            (Some(a), Some(b)) if !a.is_empty() && !a.starts_with("W/") && !b.starts_with("W/") => {
                a == b
            }
            _ => false,
        };
        let total_match = match (saved_total, new_total) {
            (Some(a), Some(b)) => a == b && existing_offset <= a,
            _ => false,
        };
        strong_match && total_match
    }

    /// 解析 HTTP `206 Partial Content` 的 `Content-Range: bytes start-end/total` 响应头，校验起点与总长防错拼（G06）。
    pub fn parse_content_range(header_val: &str) -> Option<(u64, u64, u64)> {
        let rest = header_val.trim().strip_prefix("bytes ")?;
        let (range_part, total_part) = rest.split_once('/')?;
        let (start_s, end_s) = range_part.split_once('-')?;
        let start = start_s.parse::<u64>().ok()?;
        let end = end_s.parse::<u64>().ok()?;
        let total = total_part.parse::<u64>().ok()?;
        if start > end || end >= total {
            return None;
        }
        Some((start, end, total))
    }

    /// 核对上游响应状态码、`Content-Range` 与强 ETag 是否允许安全续写 `.part`；否则要求从字节 0 重建干净临时文件。
    pub fn verify_http_resume_response(
        status_code: u16,
        content_range_hdr: Option<&str>,
        saved_etag: Option<&str>,
        resp_etag: Option<&str>,
        saved_total: Option<u64>,
        existing_offset: u64,
    ) -> bool {
        if status_code != 206 || existing_offset == 0 {
            return false;
        }
        let Some((start, _end, total)) = content_range_hdr.and_then(Self::parse_content_range)
        else {
            return false;
        };
        if start != existing_offset {
            return false;
        }
        Self::can_resume_safely(saved_etag, resp_etag, saved_total, Some(total), existing_offset)
    }

    /// Execute a verified download attempt from a byte stream/chunk sequence into a unique `.part`
    /// file, stream-hash SHA-256 across resume boundaries, verify magic header & integrity,
    /// record `committing` + digest, and atomically publish `final_path` (Stage 4 M06/M07).
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_chunks_download(
        &self,
        job_id: &str,
        chunks: Vec<Vec<u8>>,
        total_bytes: u64,
        strong_etag: Option<&str>,
        requested_quality: QualityTier,
        expected_duration_ms: Option<u64>,
        overwrite: bool,
        lyric_content: Option<&str>,
    ) -> Result<DownloadOutcome, DownloadError> {
        self.execute_attempt(
            job_id,
            chunks,
            total_bytes,
            strong_etag,
            requested_quality,
            expected_duration_ms,
            overwrite,
            lyric_content,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn execute_attempt(
        &self,
        job_id: &str,
        chunks: Vec<Vec<u8>>,
        total_bytes: u64,
        strong_etag: Option<&str>,
        requested_quality: QualityTier,
        expected_duration_ms: Option<u64>,
        overwrite: bool,
        lyric_content: Option<&str>,
        claimed: Option<&str>,
    ) -> Result<DownloadOutcome, DownloadError> {
        let _permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .expect("download semaphore open");

        let manager = self.clone();
        let job_id = job_id.to_owned();
        let tag = strong_etag.map(str::to_owned);
        let lyric = lyric_content.map(str::to_owned);
        let claim = claimed.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            let _slot = _permit;
            manager.write_attempt(
                &job_id,
                chunks,
                total_bytes,
                tag.as_deref(),
                requested_quality,
                expected_duration_ms,
                overwrite,
                lyric.as_deref(),
                claim.as_deref(),
            )
        })
        .await
        .map_err(|_| DownloadError::Io(std::io::Error::other("download worker interrupted")))?
    }

    #[allow(clippy::too_many_arguments)]
    fn write_attempt(
        &self,
        job_id: &str,
        chunks: Vec<Vec<u8>>,
        total_bytes: u64,
        strong_etag: Option<&str>,
        requested_quality: QualityTier,
        expected_duration_ms: Option<u64>,
        overwrite: bool,
        lyric_content: Option<&str>,
        claimed: Option<&str>,
    ) -> Result<DownloadOutcome, DownloadError> {
        let job = self
            .store
            .get_job(job_id)?
            .ok_or(DownloadError::StaleOrCancelled)?;
        let final_path = PathBuf::from(&job.final_path);
        let parent = final_path.parent().ok_or(DownloadError::UnsafePath)?;
        if parent.ancestors().any(Path::is_symlink)
            || !job
                .job_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err(DownloadError::UnsafePath);
        }
        fs::create_dir_all(parent)?;

        // Reject symlink replacement or directory masquerading as a regular file.
        if final_path.is_dir() {
            return Err(DownloadError::UnsafePath);
        }
        if final_path.exists() && !overwrite {
            return Err(DownloadError::FileExists);
        }

        let _path_guard = self.store.try_lock_target_path(&final_path)?;

        let attempt_id = claimed
            .map(str::to_owned)
            .unwrap_or_else(|| format!("att_{}", new_id()));
        let part_path = job
            .part_path
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| parent.join(format!(".gh-{}.part", job.job_id)));

        if part_path != parent.join(format!(".gh-{}.part", job.job_id))
            || part_path.is_symlink()
            || final_path.is_symlink()
        {
            return Err(DownloadError::UnsafePath);
        }
        let part_str = part_path.to_string_lossy().into_owned();
        if !self
            .store
            .begin_attempt(job_id, &attempt_id, "transferring", Some(&part_str))?
        {
            return Err(DownloadError::StaleOrCancelled);
        }

        // Determine whether existing `.part` can safely resume or must be rebuilt cleanly.
        let existing_len = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        let resuming = Self::can_resume_safely(
            job.resource_tag.as_deref(),
            strong_etag,
            job.total_bytes,
            Some(total_bytes),
            existing_len,
        );

        let mut hasher = Sha256::new();
        let mut header_probe = Vec::with_capacity(64);
        let mut written: u64 = 0;

        // The guard is dropped after all file handles, including on early errors.
        let _cleanup = PartialCleanup {
            path: &part_path,
            store: &self.store,
            id: job_id,
            attempt: &attempt_id,
        };
        let mut file = if resuming {
            // Re-hash existing prefix so final SHA-256 covers the entire file (Stage 4 M06).
            let mut rf = File::open(&part_path)?;
            let mut buf = [0u8; 8192];
            loop {
                let n = rf.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                if header_probe.len() < 64 {
                    let take = (64 - header_probe.len()).min(n);
                    header_probe.extend_from_slice(&buf[..take]);
                }
                hasher.update(&buf[..n]);
                written += n as u64;
            }
            drop(rf);
            OpenOptions::new().append(true).open(&part_path)?
        } else {
            if part_path.exists() {
                fs::remove_file(&part_path)?
            }
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&part_path)?
        };

        let mut bytes_since_checkpoint = 0u64;
        for chunk in chunks {
            if chunk.is_empty() {
                continue;
            }
            if header_probe.len() < 64 {
                let take = (64 - header_probe.len()).min(chunk.len());
                header_probe.extend_from_slice(&chunk[..take]);
            }
            file.write_all(&chunk)?;
            hasher.update(&chunk);
            written += chunk.len() as u64;
            bytes_since_checkpoint += chunk.len() as u64;

            // Coalesce SQLite progress checkpoints every 1 MiB (Stage 4 M07).
            if bytes_since_checkpoint >= (1 << 20) {
                bytes_since_checkpoint = 0;
                self.store
                    .update_attempt_progress(
                        job_id,
                        &attempt_id,
                        "transferring",
                        written,
                        Some(total_bytes),
                        strong_etag,
                        None,
                        None,
                    )
                    .map_err(|_| DownloadError::StaleOrCancelled)?;
            }
        }
        file.sync_all()?;
        drop(file);

        // 严格核对已知总字节数与实际写入字节数相等，截断文件严禁提交（M5 修复）。
        if total_bytes > 0 && written != total_bytes {
            let _ = self.store.update_attempt_progress(
                job_id,
                &attempt_id,
                "failed",
                written,
                Some(total_bytes),
                strong_etag,
                None,
                Some("E_MUSIC_DOWNLOAD_FAILED"),
            );
            return Err(DownloadError::IntegrityFailed(format!(
                "文件长度不匹配：预期 {total_bytes} 字节，实际仅写入 {written} 字节"
            )));
        }

        // 发布前校验音频魔数与码率完整性（M04/M06）。
        self.store
            .update_attempt_progress(
                job_id,
                &attempt_id,
                "verifying",
                written,
                Some(total_bytes),
                strong_etag,
                None,
                None,
            )
            .map_err(|_| DownloadError::StaleOrCancelled)?;

        let verdict = verify_audio_integrity(
            &header_probe,
            written,
            expected_duration_ms,
            None,
            requested_quality,
        );
        if !verdict.valid {
            let reason = verdict
                .reason
                .unwrap_or_else(|| "integrity validation failed".into());
            let _ = self.store.update_attempt_progress(
                job_id,
                &attempt_id,
                "failed",
                written,
                Some(total_bytes),
                strong_etag,
                None,
                Some("E_MUSIC_DOWNLOAD_FAILED"),
            );
            return Err(DownloadError::IntegrityFailed(reason));
        }

        let digest = hex::encode(hasher.finalize());

        // 原子发布前先写入 `committing` 与目标摘要；严禁先删旧文件再 rename（防止替换失败导致旧文件丢失，M5 修复）。
        self.store
            .update_attempt_progress(
                job_id,
                &attempt_id,
                "committing",
                written,
                Some(total_bytes),
                strong_etag,
                Some(&digest),
                None,
            )
            .map_err(|_| DownloadError::StaleOrCancelled)?;

        publish_part_safely(&part_path, &final_path, overwrite)?;

        self.store
            .update_attempt_progress(
                job_id,
                &attempt_id,
                "completed",
                written,
                Some(written),
                strong_etag,
                Some(&digest),
                None,
            )
            .map_err(|_| DownloadError::StaleOrCancelled)?;

        // Write optional `.lrc` sidecar independently — lyric write failure NEVER fails completed audio!
        let lyric_path =
            lyric_content.and_then(|lrc| write_sidecar_lrc(&final_path, lrc, overwrite));

        let final_str = final_path.to_string_lossy().into_owned();
        Ok(DownloadOutcome {
            job_id: job.job_id,
            request_id: job.request_id,
            state: "completed".into(),
            file_path: final_str.clone(),
            final_path: final_str,
            lyric_path,
            sha256: digest,
            size_bytes: written,
            format: verdict.format.extension().to_owned(),
            requested_quality: requested_quality.as_str().to_owned(),
            actual_quality: verdict
                .actual_quality
                .unwrap_or_else(|| "unknown".to_owned()),
        })
    }

    /// 执行零整曲内存驻留的真 HTTP `Range`/`If-Range` 流式持久化下载并原子提交到最终路径（对齐 H02.5）。
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_streamed_download(
        &self,
        job_id: &str,
        url: &str,
        headers: &[(String, String)],
        requested_quality: QualityTier,
        expected_duration_ms: Option<u64>,
        overwrite: bool,
        lyric_content: Option<&str>,
        attempt_override: Option<&str>,
        mut on_progress: impl FnMut(u64, Option<u64>),
    ) -> Result<DownloadOutcome, DownloadError> {
        let _permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| DownloadError::StaleOrCancelled)?;

        let job = self
            .store
            .get_job(job_id)?
            .ok_or(DownloadError::StaleOrCancelled)?;
        let final_path = PathBuf::from(&job.final_path);
        if final_path.as_os_str().is_empty() {
            return Err(DownloadError::UnsafePath);
        }
        if !overwrite && final_path.exists() {
            return Err(DownloadError::FileExists);
        }
        let parent = final_path.parent().ok_or(DownloadError::UnsafePath)?;
        fs::create_dir_all(parent)?;

        let attempt_id = attempt_override
            .map(str::to_owned)
            .unwrap_or_else(new_id);
        let part_path = job
            .part_path
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| parent.join(format!(".gh-{}.part", job.job_id)));
        if part_path != parent.join(format!(".gh-{}.part", job.job_id))
            || part_path.is_symlink()
            || final_path.is_symlink()
        {
            return Err(DownloadError::UnsafePath);
        }
        let part_str = part_path.to_string_lossy().into_owned();
        if !self
            .store
            .begin_attempt(job_id, &attempt_id, "transferring", Some(&part_str))?
        {
            return Err(DownloadError::StaleOrCancelled);
        }

        let existing_len = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        let opts = gh_music::StreamToFileOptions {
            target_path: part_path.clone(),
            resume_offset: existing_len,
            expected_etag: job.resource_tag.clone(),
            expected_total: job.total_bytes,
            quality: requested_quality,
            expected_duration_ms,
        };

        let store_ref = self.store.clone();
        let job_owned = job_id.to_owned();
        let attempt_owned = attempt_id.clone();
        let mut last_checkpoint = existing_len;
        let latest_etag = std::sync::Mutex::new(job.resource_tag.clone());

        let engine = gh_music::RustMediaEngine::from_env();
        let streamed = engine
            .stream_audio_to_file(
                url,
                headers,
                &opts,
                |head| {
                    let etag_snap = {
                        let mut guard = latest_etag.lock().expect("etag lock");
                        if head.strong_etag.is_some() {
                            *guard = head.strong_etag.clone();
                        }
                        guard.clone()
                    };
                    let _ = store_ref.update_attempt_progress(
                        &job_owned,
                        &attempt_owned,
                        "transferring",
                        if head.resumed { existing_len } else { 0 },
                        head.total_bytes,
                        etag_snap.as_deref(),
                        None,
                        None,
                    );
                },
                |written, total| {
                    on_progress(written, total);
                    if written.saturating_sub(last_checkpoint) >= (1 << 20) {
                        last_checkpoint = written;
                        let etag_snap = latest_etag.lock().expect("etag lock").clone();
                        let _ = store_ref.update_attempt_progress(
                            &job_owned,
                            &attempt_owned,
                            "transferring",
                            written,
                            total,
                            etag_snap.as_deref(),
                            None,
                            None,
                        );
                    }
                },
            )
            .await
            .map_err(|e| DownloadError::IntegrityFailed(e.to_string()))?;

        self.store
            .update_attempt_progress(
                job_id,
                &attempt_id,
                "committing",
                streamed.total_written,
                streamed.total_bytes,
                streamed.strong_etag.as_deref(),
                Some(&streamed.sha256),
                None,
            )
            .map_err(|_| DownloadError::StaleOrCancelled)?;

        publish_part_safely(&part_path, &final_path, overwrite)?;

        self.store
            .update_attempt_progress(
                job_id,
                &attempt_id,
                "completed",
                streamed.total_written,
                streamed.total_bytes,
                streamed.strong_etag.as_deref(),
                Some(&streamed.sha256),
                None,
            )
            .map_err(|_| DownloadError::StaleOrCancelled)?;

        let lyric_path =
            lyric_content.and_then(|lrc| write_sidecar_lrc(&final_path, lrc, overwrite));

        let final_str = final_path.to_string_lossy().into_owned();
        Ok(DownloadOutcome {
            job_id: job_id.to_owned(),
            request_id: job.request_id,
            state: "completed".into(),
            file_path: final_str.clone(),
            final_path: final_str,
            lyric_path,
            sha256: streamed.sha256,
            size_bytes: streamed.total_written,
            format: streamed.format,
            requested_quality: requested_quality.as_str().to_owned(),
            actual_quality: streamed.actual_quality,
        })
    }

    /// Pause a running/queued job, keeping `.part` bytes intact for safe future resume.
    pub fn pause(&self, job_id: &str) -> Result<Option<AudioJobRecord>, AudioStorageError> {
        self.store.transition_control(job_id, "paused")
    }

    /// Cancel a job and delete ONLY its own `.part` temporary file (NEVER touching `final_path`).
    pub fn cancel(&self, job_id: &str) -> Result<Option<AudioJobRecord>, AudioStorageError> {
        let updated = self.store.transition_control(job_id, "cancelled")?;
        if let Some(job) = updated.as_ref().filter(|j| j.state == "cancelled") {
            if let Some(ref part) = job.part_path {
                let p = Path::new(part);
                if p.is_file()
                    && Path::new(&job.final_path)
                        .parent()
                        .is_some_and(|parent| p == parent.join(format!(".gh-{}.part", job.job_id)))
                {
                    let _ = fs::remove_file(p);
                }
            }
        }
        Ok(updated)
    }

    /// Helper to build a new queued `AudioJobRecord` with deterministic `request_hash`.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_job(
        &self,
        request_id: &str,
        scope_id: &str,
        track_id: &str,
        recording_json: String,
        options_json: String,
        quality: &str,
        final_path: &Path,
        overwrite: bool,
    ) -> Result<(AudioJobRecord, bool), AudioStorageError> {
        let now = now_unix_ms();
        let final_str = final_path.to_string_lossy().into_owned();
        let req_hash = sha256_hex(
            format!("{scope_id}|{track_id}|{quality}|{final_str}|{overwrite}").as_bytes(),
        );
        let rec = AudioJobRecord {
            job_id: format!("mjob_{}", new_id()),
            request_id: request_id.to_owned(),
            request_hash: req_hash,
            scope_id: scope_id.to_owned(),
            track_id: track_id.to_owned(),
            recording_json,
            options_json,
            source_hash: None,
            quality: quality.to_owned(),
            state: "queued".to_owned(),
            attempt_id: None,
            offset_bytes: 0,
            total_bytes: None,
            resource_tag: None,
            part_path: None,
            final_path: final_str,
            file_sha256: None,
            error_code: None,
            created_at: now,
            updated_at: now,
        };
        self.store.create_or_get(&rec)
    }
}

struct PartialCleanup<'a> {
    path: &'a Path,
    store: &'a AudioJobStore,
    id: &'a str,
    attempt: &'a str,
}
impl Drop for PartialCleanup<'_> {
    fn drop(&mut self) {
        if let Ok(Some(row)) = self.store.get_job(self.id) {
            if row.state == "cancelled"
                || (row.attempt_id.as_deref() == Some(self.attempt)
                    && matches!(
                        row.state.as_str(),
                        "failed" | "transferring" | "verifying" | "committing"
                    ))
            {
                let _ = fs::remove_file(self.path);
            }
        }
    }
}

/// Both files live on the same volume. Never replace a target in no-overwrite mode.
fn publish_part_safely(
    part_path: &Path,
    final_path: &Path,
    overwrite: bool,
) -> Result<(), DownloadError> {
    if final_path.is_symlink() || part_path.is_symlink() {
        return Err(DownloadError::UnsafePath);
    }
    if overwrite {
        fs::rename(part_path, final_path)?;
        return Ok(());
    }
    match fs::hard_link(part_path, final_path) {
        Ok(()) => {
            let _ = fs::remove_file(part_path);
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(DownloadError::FileExists)
        }
        Err(_) => {
            // Filesystems without hard links still require exclusive creation.
            let mut input = File::open(part_path)?;
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(final_path)
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        DownloadError::FileExists
                    } else {
                        DownloadError::Io(e)
                    }
                })?;
            let result = std::io::copy(&mut input, &mut output).and_then(|_| output.sync_all());
            drop(output);
            drop(input);
            if let Err(e) = result {
                let _ = fs::remove_file(final_path);
                return Err(e.into());
            }
            let _ = fs::remove_file(part_path);
            Ok(())
        }
    }
}

fn write_sidecar_lrc(audio_path: &Path, lrc: &str, overwrite: bool) -> Option<String> {
    if lrc.trim().is_empty() {
        return None;
    }
    let lrc_path = audio_path.with_extension("lrc");
    if lrc_path.exists() && !overwrite {
        return None;
    }
    let tmp = lrc_path.with_extension(format!("{}.lrc.tmp", new_id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)
        .ok()?;
    let written = file.write_all(lrc.as_bytes()).and_then(|_| file.sync_all());
    drop(file);
    if written.is_err() || publish_part_safely(&tmp, &lrc_path, overwrite).is_err() {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    Some(lrc_path.to_string_lossy().into_owned())
}
