//! Kuwo (`kw`) metadata mapping — normalizes `rid` by stripping any existing `MUSIC_` prefix.

use serde_json::{json, Value};

use crate::catalog::PlatformMusicInfo;
use crate::matching::detect_version_tag;
use crate::track::{format_track_id, MusicPlatform, TrackCandidate, VersionTag};

pub fn strip_kw_prefix(raw: &str) -> String {
    raw.trim()
        .strip_prefix("MUSIC_")
        .unwrap_or(raw.trim())
        .to_owned()
}

pub fn parse_kw_song(raw: &Value) -> Option<TrackCandidate> {
    let raw_rid = raw
        .get("rid")
        .or_else(|| raw.get("MUSICRID"))
        .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|u| u.to_string())))?;
    let rid = strip_kw_prefix(&raw_rid);
    if rid.is_empty() {
        return None;
    }
    let title = raw.get("name").or_else(|| raw.get("SONGNAME"))?.as_str()?.trim().to_owned();
    let artist = raw
        .get("artist")
        .or_else(|| raw.get("ARTIST"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let album = raw
        .get("album")
        .or_else(|| raw.get("ALBUM"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let duration_ms = raw
        .get("duration")
        .and_then(|v| v.as_u64())
        .map(|s| s * 1000)
        .or_else(|| raw.get("duration_ms").and_then(|v| v.as_u64()));
    let version_tag = detect_version_tag(&title, &artist, &album);

    Some(TrackCandidate {
        track_id: format_track_id(MusicPlatform::Kw, &rid),
        platform: MusicPlatform::Kw,
        song_id: rid,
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
    let rid = strip_kw_prefix(&info.song_id);
    json!({
        "songmid": rid,
        "rid": rid,
        "name": info.title,
        "singer": info.artist,
        "albumName": info.album
    })
}
