//! Loopback-only (`127.0.0.1:0`) per-session random-token local audio proxy for Windows Helper
//! (`MediaPlayer`) and Android APK (`Media3`) supporting `GET`, `HEAD`, `Range`, `206`, and `416`
//! (Stage 4 M05). Never acts as an open URL forwarder; signed upstream URLs never leave Core.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use gh_protocol::{new_token, now_unix_ms};
use tokio::net::TcpListener;

pub const MAX_PROXY_CACHE_BYTES: u64 = 512 << 20;

#[derive(Debug, Clone)]
pub struct ProxySessionEntry {
    pub file_path: PathBuf,
    pub mime_type: String,
    pub total_bytes: u64,
    pub expires_at_ms: i64,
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
        };
        self.entries
            .write()
            .expect("audio proxy lock")
            .insert(token.clone(), entry);
        Ok(token)
    }

    pub fn revoke(&self, token: &str) {
        self.entries.write().expect("audio proxy lock").remove(token);
    }

    pub fn revoke_all(&self) {
        self.entries.write().expect("audio proxy lock").clear();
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
        })
    }

    pub fn stream_url(&self, token: &str) -> String {
        format!("http://127.0.0.1:{}/stream/{token}", self.addr.port())
    }

    pub fn stop(self) {
        self.state.revoke_all();
        self.handle.abort();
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
    let total = entry.total_bytes;
    let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());

    let (status, start, end) = match range_hdr {
        None => (StatusCode::OK, 0u64, total.saturating_sub(1)),
        Some(raw) => match parse_byte_range(raw, total) {
            Some((s, e)) => (StatusCode::PARTIAL_CONTENT, s, e),
            None => {
                let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total}")) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, val);
                }
                return resp;
            }
        },
    };

    let len = if total == 0 { 0 } else { end - start + 1 };
    let body = if method == Method::HEAD || len == 0 {
        Body::empty()
    } else {
        let path = entry.file_path.clone();
        match tokio::task::spawn_blocking(move || read_file_slice(&path, start, len as usize)).await
        {
            Ok(Ok(bytes)) => Body::from(bytes),
            _ => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    };

    let mut resp = Response::new(body);
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(ct) = HeaderValue::from_str(&entry.mime_type) {
        h.insert(header::CONTENT_TYPE, ct);
    }
    if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
        h.insert(header::CONTENT_LENGTH, cl);
    }
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(cr) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
            h.insert(header::CONTENT_RANGE, cr);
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

fn read_file_slice(path: &PathBuf, start: u64, len: usize) -> Result<Vec<u8>, std::io::Error> {
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf)?;
    Ok(buf)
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
