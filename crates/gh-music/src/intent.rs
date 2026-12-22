//! Strict MCP audio argument validation (matching `proto/audio_args.go` & Stage 4 M08.1)
//! and search query intent parsing (Stage 4 M02).

use std::collections::HashSet;

use gh_protocol::{
    MAX_SPEECH_TOOL_ARGS_SIZE, MAX_TOOL_ARGS_SIZE, TOOL_MUSIC_CONTROL, TOOL_MUSIC_DOWNLOAD,
    TOOL_MUSIC_PLAY, TOOL_MUSIC_SEARCH, TOOL_TTS_CONTROL, TOOL_TTS_SPEAK, TOOL_TTS_VOICES,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::matching::{detect_version_tag, normalize_text};
use crate::track::VersionTag;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AudioArgsError {
    #[error("invalid or unsupported audio tool `{0}`")]
    UnknownTool(String),
    #[error("tool arguments exceed maximum size")]
    PayloadTooLarge,
    #[error("undeclared argument field `{0}`")]
    UndeclaredField(String),
    #[error("explicit null is forbidden for field `{0}`")]
    ExplicitNull(String),
    #[error("invalid argument value: {0}")]
    InvalidValue(&'static str),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioArgs {
    #[serde(default)]
    pub keyword: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub page: i32,
    #[serde(default)]
    pub limit: i32,
    #[serde(default)]
    pub track_id: String,
    #[serde(default)]
    pub song_id: String,
    #[serde(default)]
    pub quality: String,
    #[serde(default)]
    pub save_dir: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub include_lyric: bool,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub volume_pct: Option<i32>,
    #[serde(default)]
    pub show_lyric: Option<bool>,
    #[serde(default)]
    pub save_local: bool,
    #[serde(default)]
    pub marquee_mode: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub position_ms: Option<i64>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub file_path: String,
    #[serde(default)]
    pub from_clipboard: bool,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub voice: String,
    #[serde(default)]
    pub rate: String,
    #[serde(default)]
    pub pitch: String,
    #[serde(default)]
    pub style_preset: String,
    #[serde(default)]
    pub clean_markdown: Option<bool>,
    #[serde(default)]
    pub music_policy: String,
    #[serde(default)]
    pub save_audio_path: String,
    #[serde(default)]
    pub locale: String,
}

fn allowed_fields_for_tool(tool: &str) -> Option<&'static [&'static str]> {
    match tool {
        TOOL_MUSIC_SEARCH => Some(&["keyword", "platform", "page", "limit"]),
        TOOL_MUSIC_PLAY => Some(&[
            "track_id",
            "platform",
            "song_id",
            "title",
            "artist",
            "keyword",
            "path",
            "quality",
            "volume_pct",
            "show_lyric",
            "save_local",
            "marquee_mode",
        ]),
        TOOL_MUSIC_DOWNLOAD => Some(&[
            "track_id",
            "platform",
            "song_id",
            "title",
            "artist",
            "keyword",
            "quality",
            "save_dir",
            "filename",
            "include_lyric",
            "overwrite",
        ]),
        TOOL_MUSIC_CONTROL => Some(&["action", "position_ms", "volume_pct", "marquee_mode"]),
        TOOL_TTS_CONTROL => Some(&["action", "position_ms", "volume_pct", "marquee_mode"]),
        TOOL_TTS_SPEAK => Some(&[
            "text",
            "file_path",
            "from_clipboard",
            "title",
            "voice",
            "rate",
            "pitch",
            "style_preset",
            "clean_markdown",
            "volume_pct",
            "music_policy",
            "marquee_mode",
            "save_audio_path",
        ]),
        TOOL_TTS_VOICES => Some(&["locale"]),
        _ => None,
    }
}

/// Strictly validate raw MCP JSON arguments matching Go `proto.ValidateAudio`.
/// Rejects undeclared keys, explicit `null` values, out-of-range paging, missing required selectors,
/// and unsafe Windows/Unix filenames.
pub fn validate_audio_args(tool_name: &str, raw: &[u8]) -> Result<AudioArgs, AudioArgsError> {
    let allowed_slice = allowed_fields_for_tool(tool_name)
        .ok_or_else(|| AudioArgsError::UnknownTool(tool_name.to_owned()))?;
    let limit = if tool_name == TOOL_TTS_SPEAK {
        MAX_SPEECH_TOOL_ARGS_SIZE
    } else {
        MAX_TOOL_ARGS_SIZE
    };
    if raw.len() > limit {
        return Err(AudioArgsError::PayloadTooLarge);
    }
    let slice = if raw.is_empty() { b"{}" } else { raw };
    let val: Value =
        serde_json::from_slice(slice).map_err(|_| AudioArgsError::InvalidValue("malformed json"))?;
    let obj = val
        .as_object()
        .ok_or(AudioArgsError::InvalidValue("arguments must be a json object"))?;

    let allowed: HashSet<&str> = allowed_slice.iter().copied().collect();
    for (k, v) in obj {
        if !allowed.contains(k.as_str()) {
            return Err(AudioArgsError::UndeclaredField(k.clone()));
        }
        if v.is_null() {
            return Err(AudioArgsError::ExplicitNull(k.clone()));
        }
    }

    // `obj` 借用自 `val`，反序列化需要独立的 JSON 对象（保持后续 schema 校验可继续读取 `obj`）。
    let mut args: AudioArgs = serde_json::from_value(Value::Object(obj.clone()))
        .map_err(|_| AudioArgsError::InvalidValue("type mismatch"))?;
    // Go `proto.ValidateAudio` 按 schema 逐字段校验类型、枚举与上下限（字符串按 Unicode 码点计数）。
    validate_audio_schema_fields(tool_name, obj)?;
    args.track_id = args.track_id.trim().to_owned();
    args.path = args.path.trim().to_owned();
    args.file_path = args.file_path.trim().to_owned();
    args.song_id = args.song_id.trim().to_owned();
    args.platform = args.platform.trim().to_owned();
    args.title = args.title.trim().to_owned();

    if let Some(vol) = args.volume_pct {
        if !(0..=100).contains(&vol) {
            return Err(AudioArgsError::InvalidValue("volume_pct must be 0..=100"));
        }
    }

    match tool_name {
        TOOL_MUSIC_SEARCH => {
            let kw = args.keyword.trim();
            if kw.is_empty() || kw.chars().count() > 200 {
                return Err(AudioArgsError::InvalidValue("keyword must be 1..=200 chars"));
            }
            if args.platform.is_empty() {
                args.platform = "all".to_owned();
            }
            if args.page == 0 {
                args.page = 1;
            }
            if !(1..=20).contains(&args.page) {
                return Err(AudioArgsError::InvalidValue("page must be 1..=20"));
            }
            if args.limit == 0 {
                args.limit = 10;
            }
            if !(1..=30).contains(&args.limit) {
                return Err(AudioArgsError::InvalidValue("limit must be 1..=30"));
            }
        }
        TOOL_MUSIC_PLAY | TOOL_MUSIC_DOWNLOAD => {
            let has_track = !args.track_id.is_empty();
            let has_kw = !args.keyword.trim().is_empty();
            let has_path = tool_name == TOOL_MUSIC_PLAY && !args.path.is_empty();
            let has_catalog = !args.platform.is_empty() && !args.song_id.is_empty() && !args.title.is_empty();
            if !has_track && !has_kw && !has_path && !has_catalog {
                return Err(AudioArgsError::InvalidValue(
                    "missing selector (track_id, keyword, path, or platform+song_id+title)",
                ));
            }
            if args.quality.is_empty() {
                args.quality = "flac".to_owned();
            }
            if args.marquee_mode.is_empty() {
                args.marquee_mode = "flash_then_banner".to_owned();
            }
            if !args.filename.is_empty() && !valid_audio_filename(&args.filename) {
                return Err(AudioArgsError::InvalidValue("unsafe or reserved filename"));
            }
        }
        TOOL_MUSIC_CONTROL | TOOL_TTS_CONTROL => {
            if args.action.is_empty() {
                return Err(AudioArgsError::InvalidValue("action is required"));
            }
            let actions: &[&str] = if tool_name == TOOL_MUSIC_CONTROL {
                &["status", "pause", "resume", "stop", "seek", "volume", "marquee"]
            } else {
                &["status", "pause", "resume", "stop", "seek", "next_chunk", "prev_chunk", "volume", "marquee"]
            };
            if !actions.contains(&args.action.as_str()) {
                return Err(AudioArgsError::InvalidValue("unsupported control action"));
            }
            if args.action == "seek" {
                match args.position_ms {
                    Some(pos) if (0..=86_400_000).contains(&pos) => {}
                    _ => {
                        return Err(AudioArgsError::InvalidValue(
                            "seek requires position_ms in 0..=86400000",
                        ))
                    }
                }
            }
            if args.action == "volume" && args.volume_pct.is_none() {
                return Err(AudioArgsError::InvalidValue("volume requires volume_pct"));
            }
            if args.action == "marquee" && args.marquee_mode.is_empty() {
                return Err(AudioArgsError::InvalidValue("marquee requires marquee_mode"));
            }
        }
        TOOL_TTS_SPEAK => {
            let sources = [
                !args.text.trim().is_empty(),
                !args.file_path.is_empty(),
                args.from_clipboard,
            ]
            .into_iter()
            .filter(|v| *v)
            .count();
            if sources != 1 {
                return Err(AudioArgsError::InvalidValue(
                    "exactly one of text, file_path, or from_clipboard is required",
                ));
            }
            if args.style_preset.is_empty() {
                args.style_preset = "default".to_owned();
            }
        }
        TOOL_TTS_VOICES => {
            if args.locale.is_empty() {
                args.locale = "zh-CN".to_owned();
            }
        }
        _ => {}
    }
    Ok(args)
}

/// Go `AudioTools` schema 的字段级校验：字符串长度（码点）、枚举、整数上下限与布尔类型。
fn validate_audio_schema_fields(
    tool: &str,
    obj: &serde_json::Map<String, Value>,
) -> Result<(), AudioArgsError> {
    let str_bound = |key: &str, min: usize, max: usize| -> Result<(), AudioArgsError> {
        if let Some(value) = obj.get(key) {
            let text = value
                .as_str()
                .ok_or(AudioArgsError::InvalidValue("expected string"))?;
            let count = text.chars().count();
            if count < min || count > max {
                return Err(AudioArgsError::InvalidValue("string length out of range"));
            }
        }
        Ok(())
    };
    let int_bound = |key: &str, min: i64, max: i64| -> Result<(), AudioArgsError> {
        if let Some(value) = obj.get(key) {
            let number = value
                .as_i64()
                .ok_or(AudioArgsError::InvalidValue("expected integer"))?;
            if number < min || number > max {
                return Err(AudioArgsError::InvalidValue("integer out of range"));
            }
        }
        Ok(())
    };
    let bool_field = |key: &str| -> Result<(), AudioArgsError> {
        if let Some(value) = obj.get(key) {
            if !value.is_boolean() {
                return Err(AudioArgsError::InvalidValue("expected boolean"));
            }
        }
        Ok(())
    };
    let enum_field = |key: &str, choices: &[&str]| -> Result<(), AudioArgsError> {
        if let Some(value) = obj.get(key) {
            let text = value
                .as_str()
                .ok_or(AudioArgsError::InvalidValue("expected string"))?;
            if !choices.contains(&text) {
                return Err(AudioArgsError::InvalidValue("value not in enum"));
            }
        }
        Ok(())
    };
    const QUALITIES: &[&str] = &[
        "128k", "192k", "320k", "flac", "hires", "atmos", "atmos_plus", "master",
    ];
    const MARQUEES: &[&str] = &["flash_then_banner", "full", "banner_only", "silent"];
    match tool {
        TOOL_MUSIC_SEARCH => {
            str_bound("keyword", 1, 200)?;
            str_bound("platform", 0, 40)?;
            int_bound("page", 1, 20)?;
            int_bound("limit", 1, 30)?;
        }
        TOOL_MUSIC_PLAY | TOOL_MUSIC_DOWNLOAD => {
            str_bound("track_id", 0, 128)?;
            str_bound("keyword", 0, 200)?;
            str_bound("platform", 0, 40)?;
            str_bound("song_id", 0, 128)?;
            str_bound("title", 0, 200)?;
            str_bound("artist", 0, 200)?;
            enum_field("quality", QUALITIES)?;
            enum_field("marquee_mode", MARQUEES)?;
            int_bound("volume_pct", 0, 100)?;
            bool_field("show_lyric")?;
            bool_field("save_local")?;
            bool_field("include_lyric")?;
            bool_field("overwrite")?;
            if tool == TOOL_MUSIC_PLAY {
                str_bound("path", 0, 512)?;
            } else {
                str_bound("save_dir", 0, 512)?;
                str_bound("filename", 0, 200)?;
            }
        }
        TOOL_MUSIC_CONTROL => {
            enum_field(
                "action",
                &["status", "pause", "resume", "stop", "seek", "volume", "marquee"],
            )?;
            int_bound("position_ms", 0, 86_400_000)?;
            int_bound("volume_pct", 0, 100)?;
            enum_field("marquee_mode", MARQUEES)?;
        }
        TOOL_TTS_CONTROL => {
            enum_field(
                "action",
                &[
                    "status", "pause", "resume", "stop", "seek", "next_chunk", "prev_chunk", "volume",
                    "marquee",
                ],
            )?;
            int_bound("position_ms", 0, 86_400_000)?;
            int_bound("volume_pct", 0, 100)?;
            enum_field("marquee_mode", MARQUEES)?;
        }
        TOOL_TTS_SPEAK => {
            str_bound("text", 0, 50_000)?;
            str_bound("file_path", 0, 512)?;
            str_bound("title", 0, 120)?;
            str_bound("voice", 0, 80)?;
            str_bound("rate", 0, 16)?;
            str_bound("pitch", 0, 16)?;
            str_bound("save_audio_path", 0, 512)?;
            enum_field("style_preset", &["default", "poetry", "document", "news"])?;
            enum_field("music_policy", &["pause", "duck", "keep"])?;
            enum_field("marquee_mode", MARQUEES)?;
            int_bound("volume_pct", 0, 100)?;
            bool_field("from_clipboard")?;
            bool_field("clean_markdown")?;
        }
        TOOL_TTS_VOICES => {
            str_bound("locale", 0, 24)?;
        }
        _ => {}
    }
    Ok(())
}

/// Filename safety validator mirroring Go `validAudioFilename` (rejects path separators, traversal,
/// control characters, trailing dots/spaces, and Windows reserved device names CON/PRN/AUX/NUL/COM1..LPT9).
pub fn valid_audio_filename(name: &str) -> bool {
    if name.is_empty()
        || name.contains("..")
        || name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control())
        || name.trim_matches(['.', ' ']) != name
    {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    let base = upper.split('.').next().unwrap_or("").trim_end_matches(' ');
    if matches!(base, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return false;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(suffix) = base.strip_prefix(prefix) {
            if suffix.chars().count() == 1
                && suffix
                    .chars()
                    .next()
                    .is_some_and(|c| ('1'..='9').contains(&c) || matches!(c, '¹' | '²' | '³'))
            {
                return false;
            }
        }
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchIntent {
    pub raw_query: String,
    pub normalized_query: String,
    pub requested_version: VersionTag,
    pub explicit_version_requested: bool,
    pub tokens: Vec<String>,
}

/// Extract version preference BEFORE stripping noise tokens (Stage 4 M02 #2).
pub fn parse_search_intent(raw_query: &str) -> SearchIntent {
    let normalized = normalize_text(raw_query);
    let requested_version = detect_version_tag(raw_query, "", "");
    let explicit_version_requested = requested_version != VersionTag::Original
        || normalized.contains("原版")
        || normalized.contains("原唱");
    let tokens: Vec<String> = normalized
        .split_whitespace()
        .filter(|t| !matches!(*t, "伴奏" | "dj" | "dj版" | "live" | "现场" | "原版" | "原唱"))
        .map(str::to_owned)
        .collect();
    SearchIntent {
        raw_query: raw_query.trim().to_owned(),
        normalized_query: normalized,
        requested_version,
        explicit_version_requested,
        tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage4_m08_1_contract_samples_pass_and_reject_invalid() {
        // Valid search
        let s = validate_audio_args(
            TOOL_MUSIC_SEARCH,
            r#"{"keyword":"示例歌手 海岸","platform":"all","page":1,"limit":10}"#.as_bytes(),
        )
        .unwrap();
        assert_eq!(s.limit, 10);

        // Catalog play requires title
        assert!(validate_audio_args(
            TOOL_MUSIC_PLAY,
            r#"{"platform":"wy","song_id":"12345","artist":"示例歌手"}"#.as_bytes(),
        )
        .is_err());
        assert!(validate_audio_args(
            TOOL_MUSIC_PLAY,
            r#"{"platform":"wy","song_id":"12345","title":"海岸","artist":"示例歌手","quality":"320k"}"#.as_bytes(),
        )
        .is_ok());

        // Control seek requires position_ms, 0 is valid
        assert!(validate_audio_args(TOOL_MUSIC_CONTROL, br#"{"action":"seek"}"#).is_err());
        assert!(validate_audio_args(TOOL_MUSIC_CONTROL, br#"{"action":"seek","position_ms":0}"#).is_ok());

        // Reject undeclared fields and explicit null
        assert!(validate_audio_args(
            TOOL_MUSIC_PLAY,
            br#"{"track_id":"trk_wy_12345","strict_quality":true}"#
        )
        .is_err());
        assert!(validate_audio_args(
            TOOL_MUSIC_PLAY,
            br#"{"track_id":"trk_wy_12345","volume_pct":null}"#
        )
        .is_err());

        // Windows reserved names rejected
        assert!(!valid_audio_filename("CON.flac"));
        assert!(!valid_audio_filename("com1"));
        assert!(!valid_audio_filename("song."));
        assert!(valid_audio_filename("春三月 - 司南"));
    }
}
