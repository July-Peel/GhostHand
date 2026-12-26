//! 纯 Rust 音乐媒体引擎（`RustMediaEngine`）的数据模型与错误定义（彻底取代 Go `gh-media`，对齐 G01/G03）。

use gh_js_host::ScriptNetworkPolicy;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// 纯 Rust 媒体引擎实体模型，统一承载音源导入、验证、加载、五平台检索与音频流下载。
#[derive(Debug, Clone)]
pub struct RustMediaEngine {
    /// 受限脚本与上游音乐服务的出网安全策略。
    pub(crate) policy: ScriptNetworkPolicy,
}

/// 纯 Rust 媒体引擎标准化错误枚举模型。
#[derive(Debug, Error)]
pub enum MediaError {
    /// 参数缺失或非法。
    #[error("E_TOOL_ARGUMENTS")]
    InvalidArguments,
    /// 当前无可用音源脚本。
    #[error("E_MUSIC_NO_SOURCE")]
    NoSource,
    /// 未能匹配或解析到有效曲目。
    #[error("E_MUSIC_TRACK_NOT_FOUND")]
    TrackNotFound,
    /// 音源脚本内容或能力声明无效。
    #[error("E_MUSIC_SOURCE_INVALID")]
    SourceInvalid,
    /// 音源脚本下载 URL 非法或被出网策略拒绝。
    #[error("E_MUSIC_SOURCE_URL")]
    SourceUrlRejected,
    /// 音频流下载、校验或完整性检查失败。
    #[error("E_MUSIC_DOWNLOAD_FAILED")]
    DownloadFailed,
    #[error("E_MUSIC_LOCAL_IO")]
    LocalIo(#[from] std::io::Error),
    #[error("E_MUSIC_TRIAL")]
    Trial,
    #[error("E_MUSIC_RATE_LIMIT")]
    RateLimited,
    /// 引擎并发槽位已满。
    #[error("E_MUSIC_BUSY")]
    Busy,
    /// 执行超时。
    #[error("E_MUSIC_TIMEOUT")]
    Timeout,
    /// 严格无损模式下无可用完整无损音源。
    #[error("E_MUSIC_STRICT_UNAVAILABLE")]
    StrictLosslessUnavailable,
    /// 目标音频超出旧版内存缓冲上限（8 MiB），必须改用流式落盘接口 `stream_audio_to_file`。
    #[error("E_REQUIRES_STREAMING")]
    RequiresStreaming,
}

/// 单条由 Rust 引擎完成的媒体下载结果模型（含校验后元信息、强 ETag 与分块字节）。
#[derive(Debug, Clone)]
pub struct EngineDownloadOutput {
    /// 响应元信息 JSON（兼容原有 `MediaReply.metadata` 协议结构）。
    pub metadata: Value,
    /// 有界音频分块列表。
    pub chunks: Vec<Vec<u8>>,
    /// 已接收总字节数。
    pub bytes: usize,
    /// 上游返回的强 ETag（用于 G06 安全 HTTP Range 续传校验）。
    pub strong_etag: Option<String>,
}

/// 五平台统一检索结果响应模型。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSearchOutput {
    /// 经过原版/版本匹配打分排序后的候选曲目列表。
    pub candidates: Vec<Value>,
    /// 本次检索汇总命中总数。
    pub total: usize,
    /// 部分平台失败时的非致命提示列表。
    pub warnings: Vec<String>,
}
