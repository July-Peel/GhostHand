//! Loopback-only (`127.0.0.1:0`) per-session random-token local audio proxy for Windows Helper
//! (`MediaPlayer`) and Android APK (`Media3`) supporting `GET`, `HEAD`, `Range`, `206`, and `416`
//! (Stage 4 M05). Never acts as an open URL forwarder; signed upstream URLs never leave Core.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use gh_protocol::{new_token, now_unix_ms};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;

pub const MAX_PROXY_CACHE_BYTES: u64 = 512 << 20;

#[derive(Debug, Clone)]
pub struct ProxySessionEntry {
    pub file_path: PathBuf,
    pub mime_type: String,
    pub total_bytes: u64,
    pub expires_at_ms: i64,
    /// 已安全落盘可供读取的字节进度（用于 G05 边缓存边播放）。
    pub published_bytes: Arc<AtomicU64>,
    /// 写入端是否已完成全部字节落盘。
    pub finished: Arc<AtomicBool>,
    /// 写入端是否因截断、错误或用户停止而中止。
    pub failed: Arc<AtomicBool>,
    /// 写入端推进进度或结束时唤醒全部等待读取者的通知器。
    pub progress_notify: Arc<Notify>,
}

#[derive(Clone, Default)]
pub struct LocalAudioProxyState {
    entries: Arc<RwLock<HashMap<String, ProxySessionEntry>>>,
}

impl LocalAudioProxyState {
    pub fn register_file(
        &self,
        file_path: PathBuf,
        mime_type: impl Into<String>,
        total_bytes: u64,
        ttl_ms: i64,
    ) -> Result<String, &'static str> {
        if total_bytes > MAX_PROXY_CACHE_BYTES {
            return Err("audio payload exceeds 512 MiB local proxy ceiling");
        }
        let token = new_token();
        let entry = ProxySessionEntry {
            file_path,
            mime_type: mime_type.into(),
            total_bytes,
            expires_at_ms: now_unix_ms() + ttl_ms.max(60_000),
            published_bytes: Arc::new(AtomicU64::new(total_bytes)),
            finished: Arc::new(AtomicBool::new(true)),
            failed: Arc::new(AtomicBool::new(false)),
            progress_notify: Arc::new(Notify::new()),
        };
        self.entries
            .write()
            .expect("audio proxy lock")
            .insert(token.clone(), entry);
        Ok(token)
    }

    /// 注册支持边下载边播放的渐进式音频缓存会话，返回 `(token, 会话句柄)` 供写入端推进进度。
    pub fn register_progressive_file(
        &self,
        file_path: PathBuf,
        mime_type: impl Into<String>,
        expected_total_bytes: u64,
        ttl_ms: i64,
    ) -> Result<(String, ProxySessionEntry), &'static str> {
        if expected_total_bytes > MAX_PROXY_CACHE_BYTES {
            return Err("audio payload exceeds 512 MiB local proxy ceiling");
        }
        let token = new_token();
        let entry = ProxySessionEntry {
            file_path,
            mime_type: mime_type.into(),
            total_bytes: expected_total_bytes,
            expires_at_ms: now_unix_ms() + ttl_ms.max(60_000),
            published_bytes: Arc::new(AtomicU64::new(0)),
            finished: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
            progress_notify: Arc::new(Notify::new()),
        };
        self.entries
            .write()
            .expect("audio proxy lock")
            .insert(token.clone(), entry.clone());
        Ok((token, entry))
    }

    /// 写入端通知新增已落盘字节，唤醒阻塞等待未来区段的播放器读取协程。
    pub fn publish_progress(&self, token: &str, bytes_on_disk: u64) {
        if let Some(entry) = self.get_active(token) {
            if entry.finished.load(Ordering::Acquire) || entry.failed.load(Ordering::Acquire) {
                return;
            }
            if bytes_on_disk > MAX_PROXY_CACHE_BYTES
                || (entry.total_bytes > 0 && bytes_on_disk > entry.total_bytes)
            {
                entry.failed.store(true, Ordering::Release);
            } else {
                entry
                    .published_bytes
                    .fetch_max(bytes_on_disk, Ordering::AcqRel);
            }
            entry.progress_notify.notify_waiters();
        }
    }

    /// 写入端标记渐进缓存完成或失败并立即唤醒全部等待读取者。
    pub fn mark_stream_ended(&self, token: &str, final_bytes: u64, ok: bool) {
        if let Some(entry) = self.get_active(token) {
            if entry.finished.load(Ordering::Acquire) || entry.failed.load(Ordering::Acquire) {
                return;
            }
            if ok
                && final_bytes > 0
                && final_bytes <= MAX_PROXY_CACHE_BYTES
                && final_bytes >= entry.published_bytes.load(Ordering::Acquire)
                && (entry.total_bytes == 0 || final_bytes == entry.total_bytes)
            {
                entry.published_bytes.store(final_bytes, Ordering::Release);
                entry.finished.store(true, Ordering::Release);
            } else {
                entry.failed.store(true, Ordering::Release);
            }
            entry.progress_notify.notify_waiters();
        }
    }

    pub fn revoke(&self, token: &str) {
        if let Some(entry) = self
            .entries
            .write()
            .expect("audio proxy lock")
            .remove(token)
        {
            entry.failed.store(true, Ordering::Release);
            entry.progress_notify.notify_waiters();
        }
    }

    pub fn revoke_all(&self) {
        let mut map = self.entries.write().expect("audio proxy lock");
        for (_, entry) in map.drain() {
            entry.failed.store(true, Ordering::Release);
            entry.progress_notify.notify_waiters();
        }
    }

    pub fn get_active(&self, token: &str) -> Option<ProxySessionEntry> {
        let now = now_unix_ms();
        self.entries
            .read()
            .expect("audio proxy lock")
            .get(token)
            .filter(|e| e.expires_at_ms > now)
            .cloned()
    }
}

pub struct RunningAudioProxy {
    pub addr: SocketAddr,
    pub state: LocalAudioProxyState,
    handle: tokio::task::JoinHandle<()>,
    producer: Option<tokio::task::AbortHandle>,
    temporary: Option<PathBuf>,
}

impl RunningAudioProxy {
    pub async fn start() -> Result<Self, std::io::Error> {
        let state = LocalAudioProxyState::default();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let router = Router::new()
            .route("/stream/:token", get(handle_stream))
            .with_state(state.clone());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self {
            addr,
            state,
            handle,
            producer: None,
            temporary: None,
        })
    }

    pub fn stream_url(&self, token: &str) -> String {
        format!("http://127.0.0.1:{}/stream/{token}", self.addr.port())
    }

    pub(super) fn own_cache(&mut self, path: PathBuf, task: Option<tokio::task::AbortHandle>) {
        self.temporary = Some(path);
        self.producer = task;
    }

    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for RunningAudioProxy {
    fn drop(&mut self) {
        if let Some(task) = self.producer.take() {
            task.abort();
        }
        self.state.revoke_all();
        self.handle.abort();
        if let Some(path) = self.temporary.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn handle_stream(
    State(state): State<LocalAudioProxyState>,
    AxumPath(token): AxumPath<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Some(entry) = state.get_active(&token) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if entry.failed.load(Ordering::Acquire) {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let total = if entry.total_bytes == 0 && entry.finished.load(Ordering::Acquire) {
        entry.published_bytes.load(Ordering::Acquire)
    } else {
        entry.total_bytes
    };
    let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());

    let (status, start, end_opt) = match (range_hdr, total) {
        (None, 0) => (StatusCode::OK, 0u64, None),
        (None, t) => (StatusCode::OK, 0u64, Some(t.saturating_sub(1))),
        // Unknown-length streams can ignore Range and send a sequential 200 response.
        (Some(_), 0) => (StatusCode::OK, 0, None),
        (Some(raw), t) => match parse_byte_range(raw, t) {
            Some((s, e)) => (StatusCode::PARTIAL_CONTENT, s, Some(e)),
            None => {
                let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                if let Ok(val) = HeaderValue::from_str(&format!("bytes */{t}")) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, val);
                }
                return resp;
            }
        },
    };

    let known_len = end_opt.map(|e| if total == 0 { 0 } else { e - start + 1 });
    let body = if method == Method::HEAD || known_len == Some(0) {
        Body::empty()
    } else {
        // 仅等待起点处首个可读字节，绝不等待整曲下完；随后按 64 KiB 渐进流式推送（H02.5）。
        if !wait_for_progress(&entry, start.saturating_add(1), Duration::from_secs(15)).await {
            return if entry.failed.load(Ordering::Acquire) {
                StatusCode::BAD_GATEWAY.into_response()
            } else {
                StatusCode::GATEWAY_TIMEOUT.into_response()
            };
        }
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(8);
        let entry_clone = entry.clone();
        tokio::spawn(async move {
            let mut file = match tokio::fs::File::open(&entry_clone.file_path).await {
                Ok(f) => f,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };
            if let Err(err) = file.seek(std::io::SeekFrom::Start(start)).await {
                let _ = tx.send(Err(err)).await;
                return;
            }
            let mut pos = start;
            let limit_end = end_opt.map(|e| e.saturating_add(1));
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if let Some(end_excl) = limit_end {
                    if pos >= end_excl {
                        break;
                    }
                }
                let finished = entry_clone.finished.load(Ordering::Acquire);
                let published = entry_clone.published_bytes.load(Ordering::Acquire);
                if entry_clone.failed.load(Ordering::Acquire)
                    || now_unix_ms() >= entry_clone.expires_at_ms
                {
                    let _ = tx
                        .send(Err(std::io::Error::other("audio stream interrupted")))
                        .await;
                    break;
                }
                let avail = published.saturating_sub(pos);
                if avail == 0 {
                    if finished {
                        break;
                    }
                    let ready = tokio::select! {
                        _ = tx.closed() => break,
                        result = wait_for_progress(&entry_clone, pos + 1, Duration::from_secs(15)) => result,
                    };
                    if !ready {
                        if !entry_clone.finished.load(Ordering::Acquire)
                            || entry_clone.failed.load(Ordering::Acquire)
                        {
                            let _ = tx
                                .send(Err(std::io::Error::other("audio stream interrupted")))
                                .await;
                        }
                        break;
                    }
                    continue;
                }
                let max_by_end = limit_end
                    .map(|end_excl| end_excl.saturating_sub(pos))
                    .unwrap_or(u64::MAX);
                let to_read = (avail.min(max_by_end).min(buf.len() as u64)) as usize;
                if to_read == 0 {
                    break;
                }
                match file.read(&mut buf[..to_read]).await {
                    Ok(0) => {
                        if finished {
                            let _ = tx
                                .send(Err(std::io::Error::other("truncated audio cache")))
                                .await;
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Ok(n) => {
                        pos = pos.saturating_add(n as u64);
                        if tx.send(Ok(buf[..n].to_vec())).await.is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        break;
                    }
                }
            }
        });
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        Body::from_stream(stream)
    };

    let mut resp = Response::new(body);
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    if total > 0 {
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    if let Ok(ct) = HeaderValue::from_str(&entry.mime_type) {
        h.insert(header::CONTENT_TYPE, ct);
    }
    if let Some(len) = known_len {
        if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
            h.insert(header::CONTENT_LENGTH, cl);
        }
    }
    if status == StatusCode::PARTIAL_CONTENT {
        if let Some(end) = end_opt {
            if let Ok(cr) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
                h.insert(header::CONTENT_RANGE, cr);
            }
        }
    }
    resp
}

pub fn parse_byte_range(header_val: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header_val.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (s_str, e_str) = spec.split_once('-')?;
    if s_str.is_empty() {
        let suffix: u64 = e_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = s_str.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if e_str.is_empty() {
        total - 1
    } else {
        e_str.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

/// 等待渐进式缓存落盘进度达到目标区段末端（超时或写入端中止时立即返回 `false`）。
pub async fn wait_for_progress(
    entry: &ProxySessionEntry,
    needed_end: u64,
    timeout: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let notified = entry.progress_notify.notified();
        if entry.failed.load(Ordering::Acquire) || now_unix_ms() >= entry.expires_at_ms {
            return false;
        }
        let finished = entry.finished.load(Ordering::Acquire);
        let published = entry.published_bytes.load(Ordering::Acquire);
        if published >= needed_end || finished {
            return published >= needed_end;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        if tokio::time::timeout(remaining, notified).await.is_err() {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_out_of_bounds_ranges() {
        assert_eq!(parse_byte_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_byte_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_byte_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_byte_range("bytes=1000-1200", 1000), None);
        assert_eq!(parse_byte_range("bytes=50-10", 1000), None);
    }
}
