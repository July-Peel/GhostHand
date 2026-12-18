//! Kugou (`kg`) metadata mapping — preserves per-quality file hash and `albumAudioId`.

use serde_json::{json, Value};

use crate::catalog::PlatformMusicInfo;
use crate::matching::detect_version_tag;
use crate::track::{format_track_id, MusicPlatform, TrackCandidate, VersionTag};

pub fn parse_kg_song(raw: &Value) -> Option<TrackCandidate> {
    let hash = raw
        .get("hash")
        .or_else(|| raw.get("FileHash"))
        .and_then(|v| v.as_str())?
        .trim()
        .to_owned();
    if hash.is_empty() {
        return None;
    }
    let title = raw
        .get("songname")
        .or_else(|| raw.get("SongName"))
        .or_else(|| raw.get("title"))?
        .as_str()?
        .trim()
        .to_owned();
    let artist = raw
        .get("singername")
        .or_else(|| raw.get("SingerName"))
        .or_else(|| raw.get("artist"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let album = raw
        .get("album_name")
        .or_else(|| raw.get("AlbumName"))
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
        track_id: format_track_id(MusicPlatform::Kg, &hash),
        platform: MusicPlatform::Kg,
        song_id: hash,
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
    let album_audio_id = info
        .extra
        .get("albumAudioId")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    json!({
        "hash": info.song_id,
        "albumAudioId": album_audio_id,
        "name": info.title,
        "singer": info.artist,
        "albumName": info.album
    })
}
