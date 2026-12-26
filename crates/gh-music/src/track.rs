//! Platform track identities (`trk_<platform>_<id>`) and version classification.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicPlatform {
    Wy,
    Tx,
    Kg,
    Kw,
    Mg,
}

impl MusicPlatform {
    /// 按协议平台短码（`wy` / `tx` / `kg` / `kw` / `mg`）解析平台枚举。
    pub fn from_wire(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "wy" => Some(Self::Wy),
            "tx" => Some(Self::Tx),
            "kg" => Some(Self::Kg),
            "kw" => Some(Self::Kw),
            "mg" => Some(Self::Mg),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wy => "wy",
            Self::Tx => "tx",
            Self::Kg => "kg",
            Self::Kw => "kw",
            Self::Mg => "mg",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionTag {
    Original,
    Live,
    Dj,
    Remix,
    Cover,
    Accompaniment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackCandidate {
    pub track_id: String,
    pub platform: MusicPlatform,
    /// Platform-native song ID stored strictly as string to avoid float precision loss.
    pub song_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: Option<u64>,
    pub version_tag: VersionTag,
    pub is_original: bool,
    pub qualities: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pic: String,
}

/// Build canonical track identifier `trk_<platform>_<id>`, stripping duplicate `MUSIC_` prefix on `kw`.
pub fn format_track_id(platform: MusicPlatform, raw_song_id: &str) -> String {
    let cleaned = match platform {
        MusicPlatform::Kw => raw_song_id.strip_prefix("MUSIC_").unwrap_or(raw_song_id),
        _ => raw_song_id,
    };
    format!("trk_{}_{}", platform.as_str(), cleaned.trim())
}
