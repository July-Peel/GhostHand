//! Migu (`mg`) metadata mapping — preserves `copyrightId` strictly.

use serde_json::{json, Value};

use crate::catalog::PlatformMusicInfo;
use crate::matching::detect_version_tag;
use crate::track::{format_track_id, MusicPlatform, TrackCandidate, VersionTag};

pub fn parse_mg_song(raw: &Value) -> Option<TrackCandidate> {
    let copyright_id = raw
        .get("copyrightId")
        .or_else(|| raw.get("id"))
        .and_then(|v| v.as_str())?
        .trim()
        .to_owned();
    if copyright_id.is_empty() {
        return None;
    }
    let title = raw.get("name").or_else(|| raw.get("title"))?.as_str()?.trim().to_owned();
    let artist = raw
        .get("singer")
        .or_else(|| raw.get("artist"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let album = raw
        .get("albumName")
        .or_else(|| raw.get("album"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let duration_ms = raw.get("duration_ms").and_then(|v| v.as_u64());
    let version_tag = detect_version_tag(&title, &artist, &album);

    Some(TrackCandidate {
        track_id: format_track_id(MusicPlatform::Mg, &copyright_id),
        platform: MusicPlatform::Mg,
        song_id: copyright_id,
        title,
        artist,
        album,
        duration_ms,
        version_tag,
        is_original: version_tag == VersionTag::Original,
        qualities: vec!["128k".into(), "320k".into(), "flac".into()],
    })
}

pub fn build_music_info(info: &PlatformMusicInfo) -> Value {
    json!({
        "copyrightId": info.song_id,
        "songmid": info.song_id,
        "name": info.title,
        "singer": info.artist,
        "albumName": info.album
    })
}
