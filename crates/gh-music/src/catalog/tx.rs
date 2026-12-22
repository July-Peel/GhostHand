//! QQ Music (`tx`) metadata mapping — strictly separates `songmid`, numeric `songId`, and `strMediaMid`.

use super::{MusicPlatform, PlatformMusicInfo, TrackCandidate};
use serde_json::Value;

pub fn parse_tx_song(raw: &Value) -> Option<TrackCandidate> {
    super::parse_song(MusicPlatform::Tx, raw)
}

pub fn build_music_info(info: &PlatformMusicInfo) -> Value {
    info.to_lx_music_info()
}
