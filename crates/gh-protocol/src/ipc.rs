//! Line-delimited UTF-8 JSON-RPC 2.0 IPC protocol for Windows Helper and Android APK.
//! Mirrors `frontend/core/cmd/core/helper_ipc.go` and `CoreIpcClient.kt`.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use thiserror::Error;

use crate::tools::TaskDisplay;
use crate::wire::TaskRef;

/// Kotlin / Android APK IPC receive frame limit (320 KiB, Stage 4 §2 C02).
pub const ANDROID_IPC_MAX_FRAME_BYTES: usize = 320 << 10;
/// Windows Named Pipe IPC frame limit (4 MiB to accommodate JPEG screenshots).
pub const WINDOWS_IPC_MAX_FRAME_BYTES: usize = 4 << 20;

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("frame exceeds maximum size ({actual} > {limit} bytes)")]
    FrameTooLarge { actual: usize, limit: usize },
    #[error("invalid utf-8 frame")]
    InvalidUtf8,
    #[error("invalid json-rpc 2.0 frame: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("unsupported json-rpc version: {0}")]
    UnsupportedVersion(String),
}

/// Raw JSON-RPC 2.0 line frame matching `helperFrame` in `helper_ipc.go`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelperFrame {
    #[serde(rename = "jsonrpc")]
    pub jsonrpc: String,
    #[serde(rename = "id", default, skip_serializing_if = "is_zero_u64")]
    pub id: u64,
    #[serde(rename = "method", default, skip_serializing_if = "String::is_empty")]
    pub method: String,
    #[serde(rename = "params", default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Box<RawValue>>,
    #[serde(rename = "result", default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Box<RawValue>>,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

impl HelperFrame {
    pub fn request<T: Serialize>(id: u64, method: impl Into<String>, params: &T) -> Result<Self, IpcError> {
        Ok(Self {
            jsonrpc: "2.0".to_owned(),
            id,
            method: method.into(),
            params: Some(serde_json::value::to_raw_value(params)?),
            result: None,
        })
    }

    pub fn notification<T: Serialize>(method: impl Into<String>, params: &T) -> Result<Self, IpcError> {
        Ok(Self {
            jsonrpc: "2.0".to_owned(),
            id: 0,
            method: method.into(),
            params: Some(serde_json::value::to_raw_value(params)?),
            result: None,
        })
    }

    pub fn response<T: Serialize>(id: u64, result: &T) -> Result<Self, IpcError> {
        Ok(Self {
            jsonrpc: "2.0".to_owned(),
            id,
            method: String::new(),
            params: None,
            result: Some(serde_json::value::to_raw_value(result)?),
        })
    }

    /// Encode as a single UTF-8 JSON line terminated with `\n`.
    pub fn encode_line(&self, max_bytes: usize) -> Result<Vec<u8>, IpcError> {
        let mut bytes = serde_json::to_vec(self)?;
        bytes.push(b'\n');
        if bytes.len() > max_bytes {
            return Err(IpcError::FrameTooLarge {
                actual: bytes.len(),
                limit: max_bytes,
            });
        }
        Ok(bytes)
    }

    /// Parse a single JSON line (with or without trailing `\r\n` or `\n`).
    pub fn decode_line(line: &[u8], max_bytes: usize) -> Result<Self, IpcError> {
        if line.len() > max_bytes {
            return Err(IpcError::FrameTooLarge {
                actual: line.len(),
                limit: max_bytes,
            });
        }
        let text = std::str::from_utf8(line).map_err(|_| IpcError::InvalidUtf8)?;
        let frame: Self = serde_json::from_str(text.trim_end_matches(['\r', '\n']))?;
        if frame.jsonrpc != "2.0" {
            return Err(IpcError::UnsupportedVersion(frame.jsonrpc));
        }
        Ok(frame)
    }

    pub fn is_notification(&self) -> bool {
        self.id == 0 && !self.method.is_empty()
    }

    pub fn is_request(&self) -> bool {
        self.id > 0 && !self.method.is_empty()
    }

    pub fn is_response(&self) -> bool {
        self.id > 0 && self.method.is_empty()
    }
}

/// Incremental line splitter handling fragmented reads, sticky packets, and max frame size.
#[derive(Debug, Default)]
pub struct LineFrameDecoder {
    buf: Vec<u8>,
    max_frame_bytes: usize,
}

impl LineFrameDecoder {
    pub fn new(max_frame_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_frame_bytes,
        }
    }

    /// Feed raw bytes and drain all complete frames currently buffered.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<HelperFrame>, IpcError> {
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line = self.buf[..pos].to_vec();
            self.buf.drain(..=pos);
            if line.is_empty() || line == b"\r" {
                continue;
            }
            frames.push(HelperFrame::decode_line(&line, self.max_frame_bytes)?);
        }
        if self.buf.len() > self.max_frame_bytes {
            let actual = self.buf.len();
            self.buf.clear();
            return Err(IpcError::FrameTooLarge {
                actual,
                limit: self.max_frame_bytes,
            });
        }
        Ok(frames)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskOverlay {
    #[serde(flatten)]
    pub display: TaskDisplay,
    #[serde(rename = "visible")]
    pub visible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverlayControl {
    #[serde(flatten)]
    pub task: TaskRef,
    #[serde(rename = "action")]
    pub action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureReply {
    #[serde(rename = "jpeg", default, skip_serializing_if = "Option::is_none")]
    pub jpeg: Option<String>,
    #[serde(rename = "data", default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Box<RawValue>>,
    #[serde(rename = "error", default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_handles_fragmentation_and_sticky_packets() {
        let f1 = HelperFrame::request(1, "helper.heartbeat", &serde_json::json!({})).unwrap();
        let f2 = HelperFrame::response(1, &true).unwrap();
        let mut wire = f1.encode_line(ANDROID_IPC_MAX_FRAME_BYTES).unwrap();
        wire.extend_from_slice(&f2.encode_line(ANDROID_IPC_MAX_FRAME_BYTES).unwrap());

        let mut dec = LineFrameDecoder::new(ANDROID_IPC_MAX_FRAME_BYTES);
        let mid = wire.len() / 2;
        let first = dec.push(&wire[..mid]).unwrap();
        let second = dec.push(&wire[mid..]).unwrap();
        let all: Vec<_> = first.into_iter().chain(second).collect();
        assert_eq!(all.len(), 2);
        assert!(all[0].is_request());
        assert_eq!(all[0].id, 1);
        assert!(all[1].is_response());
    }

    #[test]
    fn decoder_rejects_oversized_frame() {
        let mut dec = LineFrameDecoder::new(64);
        let oversized = vec![b'a'; 100];
        assert!(matches!(
            dec.push(&oversized),
            Err(IpcError::FrameTooLarge { .. })
        ));
    }
}
