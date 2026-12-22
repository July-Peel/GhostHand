//! Migu (`mg`) metadata mapping — preserves `copyrightId` strictly.

use super::{MusicPlatform, PlatformMusicInfo, TrackCandidate};
use serde_json::Value;

pub fn parse_mg_song(raw: &Value) -> Option<TrackCandidate> {
    super::parse_song(MusicPlatform::Mg, raw)
}

pub fn build_music_info(info: &PlatformMusicInfo) -> Value {
    info.to_lx_music_info()
}
