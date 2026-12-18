//! NetEase Cloud Music (`wy`) metadata mapping — preserves large integer IDs strictly as strings.

use serde_json::{json, Value};

use crate::catalog::PlatformMusicInfo;
use crate::matching::detect_version_tag;
use crate::track::{format_track_id, MusicPlatform, TrackCandidate, VersionTag};

pub fn parse_wy_song(raw: &Value) -> Option<TrackCandidate> {
    let song_id = raw
        .get("id")
        .or_else(|| raw.get("songId"))
        .and_then(value_to_string_id)?;
    let title = raw.get("name").or_else(|| raw.get("title"))?.as_str()?.trim().to_owned();
    let artist = raw
        .get("ar")
        .or_else(|| raw.get("artists"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("name").and_then(|n| n.as_str()))
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .or_else(|| raw.get("artist").and_then(|v| v.as_str()).map(str::to_owned))
        .unwrap_or_default();
    let album = raw
        .get("al")
        .or_else(|| raw.get("album"))
        .and_then(|a| a.get("name").and_then(|n| n.as_str()).or_else(|| a.as_str()))
        .unwrap_or("")
        .to_owned();
    let duration_ms = raw.get("dt").or_else(|| raw.get("duration_ms")).and_then(|v| v.as_u64());
    let version_tag = detect_version_tag(&title, &artist, &album);

    Some(TrackCandidate {
        track_id: format_track_id(MusicPlatform::Wy, &song_id),
        platform: MusicPlatform::Wy,
        song_id,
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
        "songmid": info.song_id,
        "id": info.song_id,
        "songId": info.song_id,
        "name": info.title,
        "singer": info.artist,
        "albumName": info.album,
        "interval": info.duration_ms.unwrap_or(0) / 1000
    })
}

fn value_to_string_id(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    if let Some(u) = v.as_u64() {
        return Some(u.to_string());
    }
    if let Some(i) = v.as_i64() {
        if i > 0 {
            return Some(i.to_string());
        }
    }
    None
}
