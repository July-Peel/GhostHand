//! Kugou (`kg`) metadata mapping — preserves per-quality file hash and `albumAudioId`.

use super::{MusicPlatform, PlatformMusicInfo, TrackCandidate};
use serde_json::Value;

pub fn parse_kg_song(raw: &Value) -> Option<TrackCandidate> {
    super::parse_song(MusicPlatform::Kg, raw)
}

pub fn build_music_info(info: &PlatformMusicInfo) -> Value {
    info.to_lx_music_info()
}
