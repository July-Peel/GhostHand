//! Five-platform native metadata catalog mappers (`wy`, `tx`, `kg`, `kw`, `mg`) preserving
//! string IDs and platform-specific `musicInfo` layouts (Stage 4 M02).

pub mod kg;
pub mod kw;
pub mod mg;
pub mod tx;
pub mod wy;

use crate::track::{format_track_id, TrackCandidate, VersionTag};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::track::MusicPlatform;

/// Platform-native metadata preserved alongside normalized `TrackCandidate` so LX scripts
/// always receive the exact fields expected by that platform (never cross-feeding platform IDs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformMusicInfo {
    pub platform: MusicPlatform,
    pub song_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub extra: Value,
}

fn field(row: &Value, names: &[&str]) -> Option<String> {
    for obj in [row, &row["meta"]] {
        for &name in names {
            let text = match &obj[name] {
                Value::String(s) => s.trim().to_owned(),
                Value::Number(n) if n.is_u64() || n.is_i64() => n.to_string(),
                _ => continue,
            };
            if !text.is_empty()
                && text.len() <= 1024
                && !text.contains("://")
                && !text.contains('\0')
            {
                return Some(text);
            }
        }
    }
    None
}

fn url_field(row: &Value, names: &[&str]) -> Option<String> {
    for obj in [row, &row["meta"]] {
        for &name in names {
            let Some(raw) = obj[name].as_str() else {
                continue;
            };
            let text = raw.trim();
            if (text.starts_with("https://") || text.starts_with("http://"))
                && text.len() <= 1024
                && !text.chars().any(char::is_control)
            {
                return Some(text.to_owned());
            }
        }
    }
    None
}

fn clean(text: &str) -> String {
    let mut output = String::new();
    let mut rest = text;
    while let Some((head, tail)) = rest.split_once('<') {
        let Some((_, after)) = tail.split_once('>') else {
            break;
        };
        output.push_str(head);
        rest = after;
    }
    output.push_str(rest);
    output
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn album(row: &Value) -> &Value {
    for obj in [row, &row["meta"]] {
        for value in [&obj["album"], &obj["al"], &obj["albums"][0]] {
            if value.is_object() {
                return value;
            }
        }
    }
    &Value::Null
}

fn duration(row: &Value) -> Option<u64> {
    let millis = field(row, &["duration_ms", "dt"]);
    let raw = millis.clone().or_else(|| {
        field(
            row,
            &["duration", "Duration", "DURATION", "interval", "length"],
        )
    })?;
    let ms = if let Some((minutes, seconds)) = raw.split_once(':') {
        (minutes.parse::<u64>().ok()? as f64 * 60.0 + seconds.parse::<f64>().ok()?) * 1000.0
    } else {
        let n = raw.parse::<f64>().ok()?;
        if millis.is_none() && n < 10000.0 {
            n * 1000.0
        } else {
            n
        }
    };
    (ms.is_finite() && ms > 0.0 && ms <= 86_400_000.0).then_some(ms as u64)
}

fn parse_song(platform: MusicPlatform, row: &Value) -> Option<TrackCandidate> {
    let id = match platform {
        MusicPlatform::Wy => field(row, &["songId", "id", "songmid", "mid"])?,
        MusicPlatform::Tx => field(
            row,
            &["songmid", "songMid", "mid", "id", "songId", "songid"],
        )?,
        MusicPlatform::Kg => field(
            row,
            &["hash", "FileHash", "fileHash", "id", "songmid", "songId"],
        )?,
        MusicPlatform::Kw => kw::strip_kw_prefix(&field(
            row,
            &["rid", "MUSICRID", "musicrid", "id", "songmid", "songId"],
        )?),
        MusicPlatform::Mg => field(
            row,
            &["copyrightId", "copyrightID", "id", "songmid", "songId"],
        )?,
    };
    if id.is_empty() || id.chars().count() > 121 || id.chars().any(char::is_control) {
        return None;
    }
    let title = clean(&field(
        row,
        &[
            "name",
            "title",
            "songName",
            "songname",
            "SongName",
            "SONGNAME",
            "audioName",
        ],
    )?);
    if title.is_empty() {
        return None;
    }
    let mut artist = field(
        row,
        &[
            "singer",
            "artist",
            "artistName",
            "singerName",
            "singername",
            "SingerName",
            "ARTIST",
            "singers",
        ],
    )
    .unwrap_or_default();
    if artist.is_empty() {
        for key in [
            "singer",
            "singers",
            "artists",
            "ar",
            "singerList",
            "singerName",
            "artist",
        ] {
            let Some(list) = row[key].as_array() else {
                continue;
            };
            artist = list
                .iter()
                .take(32)
                .filter_map(|item| {
                    item.as_str()
                        .map(str::to_owned)
                        .or_else(|| field(item, &["name", "nameCN", "artistName", "singerName"]))
                })
                .collect::<Vec<_>>()
                .join(" / ");
            if !artist.is_empty() {
                break;
            }
        }
    }
    let artist = clean(&artist);
    let album_name = clean(
        &field(
            row,
            &[
                "albumName",
                "albumname",
                "album_name",
                "album",
                "AlbumName",
                "ALBUM",
            ],
        )
        .or_else(|| field(album(row), &["name", "title", "albumName"]))
        .unwrap_or_default(),
    );
    let pic = url_field(row, &["pic", "picUrl", "cover", "img"])
        .or_else(|| url_field(album(row), &["picUrl", "pic", "cover"]))
        .unwrap_or_default();
    let version_tag = crate::matching::detect_version_tag(&title, &artist, &album_name);
    Some(TrackCandidate {
        track_id: format_track_id(platform, &id),
        platform,
        song_id: id,
        title,
        artist,
        album: album_name,
        duration_ms: duration(row),
        version_tag,
        is_original: version_tag == VersionTag::Original,
        qualities: vec!["128k".into(), "320k".into(), "flac".into()],
        pic,
    })
}

impl PlatformMusicInfo {
    pub fn to_lx_music_info(&self) -> Value {
        let row = &self.extra;
        let id = if self.platform == MusicPlatform::Kw {
            kw::strip_kw_prefix(&self.song_id)
        } else {
            self.song_id.clone()
        };
        let mut meta = json!({"id":id,"mid":id,"songmid":id});
        let mut song_id = field(row, &["songId", "songid", "song_id"]);
        match self.platform {
            MusicPlatform::Wy => song_id = Some(id.clone()),
            MusicPlatform::Tx => {
                if song_id.is_none() {
                    song_id = field(row, &["id"]).filter(|v| v.parse::<u64>().is_ok());
                }
                if let Some(media) = field(row, &["strMediaMid", "mediaId", "media_mid"])
                    .or_else(|| field(&row["file"], &["media_mid", "mediaMid"]))
                {
                    meta["strMediaMid"] = json!(media);
                    meta["mediaId"] = json!(media);
                }
            }
            MusicPlatform::Kg => {
                meta["hash"] = json!(id);
                if let Some(audio) = field(
                    row,
                    &[
                        "albumAudioId",
                        "album_audio_id",
                        "AlbumAudioID",
                        "audioId",
                        "Audioid",
                        "audio_id",
                    ],
                ) {
                    meta["albumAudioId"] = json!(audio);
                }
            }
            MusicPlatform::Kw => meta["rid"] = json!(id),
            MusicPlatform::Mg => meta["copyrightId"] = json!(id),
        }
        if let Some(album_id) = field(
            row,
            &[
                "albumId", "albumid", "albumID", "AlbumID", "ALBUMID", "album_id",
            ],
        )
        .or_else(|| field(album(row), &["id", "albumId", "albumid"]))
        {
            meta["albumId"] = json!(album_id);
        }
        if let Some(album_mid) = field(row, &["albumMid", "albumMID", "albummid", "album_mid"])
            .or_else(|| field(album(row), &["mid", "albumMid"]))
        {
            meta["albumMid"] = json!(album_mid);
        }
        meta["albumName"] = json!(self.album);
        if self.platform != MusicPlatform::Tx || song_id.is_some() {
            meta["songId"] = json!(song_id.as_deref().unwrap_or(&id));
        }
        let mut info = meta.clone();
        if song_id.is_none() {
            meta["songId"] = json!(id);
        }
        let seconds = self.duration_ms.unwrap_or_default() / 1000;
        info["meta"] = meta;
        info["source"] = json!(self.platform.as_str());
        info["name"] = json!(self.title);
        info["singer"] = json!(self.artist);
        info["duration"] = json!(seconds);
        info["interval"] = json!(format!("{:02}:{:02}", seconds / 60, seconds % 60));
        info
    }
}

pub(crate) type CatalogRows = Vec<(TrackCandidate, PlatformMusicInfo)>;

pub(crate) fn decode_catalog(
    platform: MusicPlatform,
    body: &Value,
    limit: usize,
) -> (CatalogRows, usize) {
    let mut total = 0usize;
    let mut stack = vec![(body, 0)];
    let mut seen = std::collections::HashSet::new();
    let mut found = Vec::new();
    while let Some((value, depth)) = stack.pop() {
        if found.len() >= limit {
            break;
        }
        if depth > 12 {
            continue;
        }
        if let Some(items) = value.as_array() {
            stack.extend(items.iter().take(1024).rev().map(|item| (item, depth + 1)));
        } else if value.is_object() {
            if let Some(track) = parse_song(platform, value) {
                if seen.insert(track.track_id.clone()) {
                    let info = PlatformMusicInfo {
                        platform,
                        song_id: track.song_id.clone(),
                        title: track.title.clone(),
                        artist: track.artist.clone(),
                        album: track.album.clone(),
                        duration_ms: track.duration_ms,
                        extra: value.clone(),
                    };
                    found.push((track, info));
                }
                continue;
            }
            if let Some(count) = field(
                value,
                &[
                    "total",
                    "songCount",
                    "totalnum",
                    "TOTAL",
                    "totalCount",
                    "sum",
                ],
            )
            .and_then(|v| v.parse::<u32>().ok())
            {
                total = total.max(count as usize);
            }
            for key in [
                "list",
                "songs",
                "info",
                "abslist",
                "data",
                "result",
                "song",
                "musics",
                "musicList",
                "items",
                "item_song",
                "songResultData",
                "resultList",
                "lists",
                "body",
                "music.search.SearchCgiService",
                "req",
                "req_0",
                "req_1",
                "baseInfo",
                "simpleSongData",
            ]
            .into_iter()
            .rev()
            {
                if let Some(child) = value.get(key) {
                    stack.push((child, depth + 1));
                }
            }
        }
    }
    total = total.max(found.len());
    (found, total)
}
