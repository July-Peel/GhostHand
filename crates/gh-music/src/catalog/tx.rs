//! QQ Music (`tx`) metadata mapping — strictly separates `songmid`, numeric `songId`, and `strMediaMid`.

use serde_json::{json, Value};

use crate::catalog::PlatformMusicInfo;
use crate::matching::detect_version_tag;
use crate::track::{format_track_id, MusicPlatform, TrackCandidate, VersionTag};

pub fn parse_tx_song(raw: &Value) -> Option<TrackCandidate> {
    let songmid = raw
        .get("mid")
        .or_else(|| raw.get("songmid"))
        .and_then(|v| v.as_str())?
        .trim()
        .to_owned();
    if songmid.is_empty() {
        return None;
    }
    let title = raw.get("name").or_else(|| raw.get("title"))?.as_str()?.trim().to_owned();
    let artist = raw
        .get("singer")
        .and_then(|v| {
            if let Some(s) = v.as_str() {
                Some(s.to_owned())
            } else {
                v.as_array().map(|arr| {
                    arr.iter()
                        .filter_map(|a| a.get("name").and_then(|n| n.as_str()))
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
            }
        })
        .unwrap_or_default();
    let album = raw
        .get("album")
        .and_then(|a| a.get("name").and_then(|n| n.as_str()).or_else(|| a.as_str()))
        .unwrap_or("")
        .to_owned();
    let duration_ms = raw
        .get("interval")
        .and_then(|v| v.as_u64())
        .map(|s| s * 1000)
        .or_else(|| raw.get("duration_ms").and_then(|v| v.as_u64()));
    let version_tag = detect_version_tag(&title, &artist, &album);

    Some(TrackCandidate {
        track_id: format_track_id(MusicPlatform::Tx, &songmid),
        platform: MusicPlatform::Tx,
        song_id: songmid,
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
    let str_media_mid = info
        .extra
        .get("strMediaMid")
        .and_then(|v| v.as_str())
        .unwrap_or(&info.song_id);
    let numeric_id = info
        .extra
        .get("songId")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let album_mid = info
        .extra
        .get("albumMid")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    json!({
        "songmid": info.song_id,
        "songId": numeric_id,
        "strMediaMid": str_media_mid,
        "albumMid": album_mid,
        "name": info.title,
        "singer": info.artist,
        "albumName": info.album
    })
}
