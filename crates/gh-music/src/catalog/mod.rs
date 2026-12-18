//! Five-platform native metadata catalog mappers (`wy`, `tx`, `kg`, `kw`, `mg`) preserving
//! string IDs and platform-specific `musicInfo` layouts (Stage 4 M02).

pub mod kg;
pub mod kw;
pub mod mg;
pub mod tx;
pub mod wy;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::track::MusicPlatform;

/// Platform-native metadata preserved alongside normalized `TrackCandidate` so LX scripts
/// always receive the exact fields expected by that platform (never cross-feeding platform IDs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformMusicInfo {
    pub platform: MusicPlatform,
    pub song_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub extra: Value,
}

impl PlatformMusicInfo {
    pub fn to_lx_music_info(&self) -> Value {
        match self.platform {
            MusicPlatform::Wy => wy::build_music_info(self),
            MusicPlatform::Tx => tx::build_music_info(self),
            MusicPlatform::Kg => kg::build_music_info(self),
            MusicPlatform::Kw => kw::build_music_info(self),
            MusicPlatform::Mg => mg::build_music_info(self),
        }
    }
}
