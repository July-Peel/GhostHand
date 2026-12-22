//! NetEase Cloud Music (`wy`) metadata mapping — preserves large integer IDs strictly as strings.

use super::{MusicPlatform, PlatformMusicInfo, TrackCandidate};
use serde_json::Value;

pub fn parse_wy_song(raw: &Value) -> Option<TrackCandidate> {
    super::parse_song(MusicPlatform::Wy, raw)
}

pub fn build_music_info(info: &PlatformMusicInfo) -> Value {
    info.to_lx_music_info()
}
