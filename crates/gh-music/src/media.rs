//! 纯 Rust 音乐媒体引擎适配层：直接委托 `RustMediaEngine` 执行 5 类媒体动作，彻底移除 Go `gh-media` 子进程与构建依赖（对齐 G01）。

use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::engine_models::RustMediaEngine;
use crate::quality::QualityTier;

static WORKERS: Semaphore = Semaphore::const_new(2);

/// 兼容既有消费方的媒体引擎返回载体模型。
///
/// 注意：内存 `chunks` 仅服务于 <= 8 MiB 的小负载/兼容测试；大音频生产下载必须走
/// `RustMediaEngine::stream_audio_to_file`，超过 8 MiB 将返回 `E_REQUIRES_STREAMING`。
pub struct MediaReply {
    /// 结构化元信息 JSON（供 import / verify / load / search / download 消费）。
    pub metadata: Value,
    /// 有界音频分块数据（仅 <= 8 MiB 的遗留 `download` 动作填充，大文件请使用流式落盘接口）。
    pub chunks: Vec<Vec<u8>>,
    /// 已接收音频总字节数。
    pub bytes: usize,
}

/// 以无进度回调的方式执行一次纯 Rust 媒体引擎请求。
pub async fn request(input: Value) -> Result<MediaReply, &'static str> {
    request_with_progress(input, |_, _| {}).await
}

/// 按动作类型限时并限流执行纯 Rust 媒体引擎请求（支持 `import` / `verify` / `load` / `search` / `download`）。
pub async fn request_with_progress(
    input: Value,
    progress: impl FnMut(usize, Option<u64>),
) -> Result<MediaReply, &'static str> {
    let action = input["action"].as_str().ok_or("E_TOOL_ARGUMENTS")?;
    let limit = match action {
        "download" => 125,
        "verify" => 100,
        "load" | "search" => 25,
        "import" => 15,
        _ => return Err("E_TOOL_ARGUMENTS"),
    };
    let _permit = WORKERS.try_acquire().map_err(|_| "E_MUSIC_BUSY")?;
    tokio::time::timeout(
        Duration::from_secs(limit),
        dispatch_rust_engine(&input, action, progress),
    )
    .await
    .map_err(|_| "E_MUSIC_TIMEOUT")?
}

/// 将 5 类媒体动作直接路由到纯 Rust `RustMediaEngine` 类型化方法。
async fn dispatch_rust_engine(
    input: &Value,
    action: &str,
    progress: impl FnMut(usize, Option<u64>),
) -> Result<MediaReply, &'static str> {
    let engine = RustMediaEngine::from_env();
    match action {
        "import" => {
            let url = input["url"].as_str().ok_or("E_TOOL_ARGUMENTS")?;
            let meta = engine
                .import_script_url(url)
                .await
                .map_err(|e| e.as_code())?;
            Ok(MediaReply {
                metadata: meta,
                chunks: Vec::new(),
                bytes: 0,
            })
        }
        "verify" => {
            let script = input["script"].as_str().ok_or("E_TOOL_ARGUMENTS")?;
            let platforms: Vec<String> = input["platforms"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let lossless = input["lossless"].as_bool().unwrap_or(false);
            let env = input["environment"].as_str().unwrap_or("desktop");
            let meta = engine
                .verify_script(script, &platforms, lossless, env)
                .await
                .map_err(|e| e.as_code())?;
            Ok(MediaReply {
                metadata: meta,
                chunks: Vec::new(),
                bytes: 0,
            })
        }
        "load" => {
            let sources: Vec<gh_protocol::MusicSourceItem> =
                serde_json::from_value(input["sources"].clone()).map_err(|_| "E_TOOL_ARGUMENTS")?;
            let meta = engine.load_sources(&sources);
            Ok(MediaReply {
                metadata: meta,
                chunks: Vec::new(),
                bytes: 0,
            })
        }
        "search" => {
            let keyword = input["keyword"].as_str().ok_or("E_TOOL_ARGUMENTS")?;
            let platform = input["platform"].as_str().unwrap_or("all");
            let page = input["page"].as_u64().unwrap_or(1) as u32;
            let limit = input["limit"].as_u64().unwrap_or(10) as u32;
            let res = engine
                .search_catalog(keyword, platform, page, limit)
                .await
                .map_err(|e| e.as_code())?;
            let meta = serde_json::to_value(res).unwrap_or_else(|_| json!({}));
            Ok(MediaReply {
                metadata: meta,
                chunks: Vec::new(),
                bytes: 0,
            })
        }
        "download" => {
            let sources: Vec<gh_protocol::MusicSourceItem> =
                serde_json::from_value(input["sources"].clone()).unwrap_or_default();
            let platform = input["platform"].as_str().ok_or("E_TOOL_ARGUMENTS")?;
            let quality = input["quality"].as_str().unwrap_or("flac");
            let music_info = &input["music_info"];
            let duration_ms = input["duration_ms"].as_u64();
            if let Some(path) = input["stream_path"].as_str().filter(|p| !p.trim().is_empty()) {
                let resolved = engine.resolve_track_url(&sources, platform, quality, music_info).await.map_err(|e| e.as_code())?;
                let quality_tier = QualityTier::from_wire(quality).unwrap_or(QualityTier::Flac);
                let outcome = engine.stream_audio_to_file(
                    &resolved.url,
                    &resolved.headers,
                    &crate::stream_models::StreamToFileOptions { target_path: std::path::PathBuf::from(path), resume_offset: 0, expected_etag: None, expected_total: None, quality: quality_tier, expected_duration_ms: duration_ms },
                    |_| {}, |bytes, total| progress(bytes as usize, total),
                ).await.map_err(|e| e.as_code())?;
                return Ok(MediaReply { metadata: json!({"size": outcome.total_written, "format": outcome.format, "mime_type": outcome.mime_type, "sha256": outcome.sha256, "streamed": true, "path": path}), chunks: Vec::new(), bytes: outcome.total_written as usize });
            }
            let out = engine.download_track(&sources, platform, quality, music_info, duration_ms, progress).await.map_err(|e| e.as_code())?;
            Ok(MediaReply {
                metadata: out.metadata,
                chunks: out.chunks,
                bytes: out.bytes,
            })
        }
        _ => Err("E_TOOL_ARGUMENTS"),
    }
}

/// 便捷验证入口：在纯 Rust 沙盒中验证单个音源脚本。
pub async fn verify(
    script: &str,
    platforms: &[String],
    lossless: bool,
    env: &str,
) -> Result<Value, &'static str> {
    request(json!({
        "action": "verify",
        "script": script,
        "platforms": platforms,
        "lossless": lossless,
        "environment": env
    }))
    .await
    .map(|r| r.metadata)
}

/// 检查纯 Rust 媒体引擎当前是否真实就绪（彻底脱离外部 `gh-media` 可执行文件）。
pub fn available() -> bool {
    RustMediaEngine::from_env().is_ready()
}
