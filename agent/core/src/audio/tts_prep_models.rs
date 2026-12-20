//! Go 1.0 全参数兼容的 TTS 朗读输入预处理模型定义（对齐 Doc 08 第 9 节）。

use std::path::PathBuf;

/// 经过来源互斥检查、长度校验（最高 50000 字）与 Markdown 清理后的朗读任务模型。
#[derive(Debug, Clone)]
pub struct TtsSpeakInput {
    /// 文本输入来源标识（`text` / `file` / `clipboard`）。
    pub source_kind: String,
    /// 可选展示标题（用于桌面跑马灯字幕）。
    pub title: String,
    /// 清理后的待朗读正文（严禁全量写入普通日志）。
    pub cleaned_text: String,
    /// 按语义边界切分后的待合成文本分块列表。
    pub chunks: Vec<String>,
    /// 生效语音标识。
    pub voice: String,
    /// 生效语速。
    pub rate: String,
    /// 生效音调。
    pub pitch: String,
    /// 生效风格预设。
    pub style_preset: String,
    /// 朗读期间的背景音乐策略（`pause` / `duck` / `keep`）。
    pub music_policy: String,
    /// 朗读音量百分比（`0..=100`）。
    pub volume_pct: i32,
    /// 桌面字幕/跑马灯展示模式（`flash_then_banner` / `full` / `banner_only` / `silent`）。
    pub marquee_mode: String,
    /// 可选的音频导出保存路径。
    pub save_audio_path: Option<PathBuf>,
}
