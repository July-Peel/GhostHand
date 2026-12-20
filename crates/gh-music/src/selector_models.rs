//! 音乐播放与下载统一曲目选择器枚举的数据模型定义（对齐 G04）。

use serde::{Deserialize, Serialize};

/// 跨聊天、外部 MCP 与 Web 三端共享的曲目定位选择器枚举模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MusicSelector {
    /// 引用当前作用域检索缓存中的稳定 `track_id`。
    TrackId { track_id: String },
    /// 通过关键词即时检索并选出最佳候选曲目。
    Keyword {
        keyword: String,
        platform: Option<String>,
    },
    /// 直接通过平台名与平台原始歌曲 ID 定位。
    PlatformSong {
        platform: String,
        song_id: String,
        title: Option<String>,
        artist: Option<String>,
    },
    /// 仅播放支持的本机已授权音频文件路径（下载入口必须拒绝）。
    LocalPath { path: String },
}
