//! 流式落盘音频下载、HTTP Range/If-Range 断点续传与首包验证结果的数据模型定义（对齐 H02.5）。

use std::path::PathBuf;

use crate::quality::QualityTier;

/// 已由音源脚本解析出的直链播放/下载目标模型。
#[derive(Debug, Clone)]
pub struct ResolvedAudioUrl {
    /// 上游音频直链 URL（禁止泄漏出 Core 进程）。
    pub url: String,
    /// 请求上游音频时附带的受控 HTTP 请求头。
    pub headers: Vec<(String, String)>,
    /// 实际命中的音质档位。
    pub quality: QualityTier,
    /// 命中的音源 ID。
    pub source_id: String,
}

/// 边下边写流式音频落盘选项模型（支持强 ETag + `Range` / `If-Range` 续传）。
#[derive(Debug, Clone)]
pub struct StreamToFileOptions {
    /// 流式写入的目标本地文件路径（例如 `.part` 或播放缓存文件）。
    pub target_path: PathBuf,
    /// 已在磁盘上的安全偏移量（>0 且存在强 ETag 时尝试发送 HTTP `Range`）。
    pub resume_offset: u64,
    /// 上一次记录的强 ETag（用于 `If-Range` 与响应核对）。
    pub expected_etag: Option<String>,
    /// 上一次记录的总字节数（用于续传一致性核对）。
    pub expected_total: Option<u64>,
    /// 请求的音质档位。
    pub quality: QualityTier,
    /// 曲目预期时长（毫秒），用于码率与截断校验。
    pub expected_duration_ms: Option<u64>,
}

/// 边下边写流式下载首包通过容器魔数校验后的元数据通知模型。
#[derive(Debug, Clone)]
pub struct VerifiedAudioHead {
    /// Unknown-length streams have no size-based quality estimate until EOF.
    pub estimate: Option<crate::AudioIntegrityVerdict>,
    /// 检测到的音频扩展名（如 `flac` / `mp3` / `m4a`）。
    pub format: String,
    /// 检测到的音频 MIME 类型。
    pub mime_type: String,
    /// 上游声明的总字节数（未知时为 `None`）。
    pub total_bytes: Option<u64>,
    /// 上游返回的强 ETag（弱 ETag 或缺失时为 `None`）。
    pub strong_etag: Option<String>,
    /// 本次是否真正命中了 HTTP `206` 断点续传。
    pub resumed: bool,
}

/// 流式落盘下载完成后的最终摘要与完整性结果模型。
#[derive(Debug, Clone)]
pub struct StreamToFileOutcome {
    /// 最终落盘文件总字节数。
    pub total_written: u64,
    /// 上游声明总字节数。
    pub total_bytes: Option<u64>,
    /// 本次传输是否命中了 HTTP `206` 断点续传。
    pub resumed: bool,
    /// 上游强 ETag（可供下一次续传保存）。
    pub strong_etag: Option<String>,
    /// 整文件（含已续传前缀）的流式 SHA-256 十六进制摘要。
    pub sha256: String,
    /// 检测到的音频扩展名。
    pub format: String,
    /// 检测到的音频 MIME 类型。
    pub mime_type: String,
    /// 经完整性校验认定的实际音质档位。
    pub actual_quality: String,
}
