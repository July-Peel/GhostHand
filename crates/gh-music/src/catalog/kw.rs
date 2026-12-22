//! Kuwo (`kw`) metadata mapping — normalizes `rid` by stripping any existing `MUSIC_` prefix.

use super::{MusicPlatform, PlatformMusicInfo, TrackCandidate};
use serde_json::Value;

pub fn strip_kw_prefix(raw: &str) -> String {
    raw.trim()
        .strip_prefix("MUSIC_")
        .unwrap_or(raw.trim())
        .to_owned()
}

pub fn parse_kw_song(raw: &Value) -> Option<TrackCandidate> {
    super::parse_song(MusicPlatform::Kw, raw)
}

pub fn build_music_info(info: &PlatformMusicInfo) -> Value {
    info.to_lx_music_info()
}
