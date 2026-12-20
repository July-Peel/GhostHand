//! Allowed Web arguments and safe projection of untrusted music replies.
use gh_music::QualityTier;
use serde_json::{json, Value};

use super::requests::MusicRequestError;

fn safe_text(s: &str) -> bool {
    s.len() <= 1024 && !s.contains("://") && !s.chars().any(char::is_control)
}

pub(super) fn validate(
    action: &str,
    args: &Value,
    options: Option<&Value>,
) -> Result<(), MusicRequestError> {
    use MusicRequestError::{InvalidArguments, StrictUnsupported};
    let fields = args.as_object().ok_or(InvalidArguments)?;
    if let Some(options) = options {
        let options = options.as_object().ok_or(InvalidArguments)?;
        if options.keys().any(|k| k != "strict_quality") {
            return Err(InvalidArguments);
        }
        if let Some(strict) = options.get("strict_quality") {
            if !matches!(action, "music.play" | "music.download") || !strict.is_boolean() {
                return Err(InvalidArguments);
            }
            // No current hello field negotiates enforcement of strict quality.
            if strict == true {
                return Err(StrictUnsupported);
            }
        }
    }
    let only = |allowed: &[&str]| fields.keys().all(|k| allowed.contains(&k.as_str()));
    let text = |key: &str| {
        args[key]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && safe_text(s))
    };
    let platform = matches!(
        args["platform"].as_str(),
        Some("wy" | "tx" | "kg" | "kw" | "mg")
    );
    let valid = match action {
        "music.search" => {
            only(&["keyword", "platform", "page", "limit"])
                && text("keyword")
                && (!fields.contains_key("platform") || platform || args["platform"] == "all")
                && fields
                    .get("page")
                    .map_or(true, |v| matches!(v.as_u64(), Some(1..=10000)))
                && fields
                    .get("limit")
                    .map_or(true, |v| matches!(v.as_u64(), Some(1..=50)))
        }
        "music.play" | "music.download" => {
            fields.iter().all(|(k, v)| match k.as_str() {
                "track_id" | "song_id" | "title" | "artist" | "album" => {
                    v.as_str().is_some_and(safe_text)
                }
                "platform" => platform,
                "quality" => v.as_str().and_then(QualityTier::from_wire).is_some(),
                "overwrite" | "include_lyric" => action == "music.download" && v.is_boolean(),
                "save_dir" => {
                    action == "music.download"
                        && v.as_str().is_some_and(|s| {
                            safe_text(s)
                                && !s.starts_with(r"\\")
                                && !s.starts_with("//")
                                && !s.split(['/', '\\']).any(|p| p == "..")
                        })
                }
                _ => false,
            }) && (text("track_id") || (platform && text("song_id")))
        }
        "music.control" => match args["action"].as_str() {
            Some("pause" | "resume" | "stop" | "status") => only(&["action"]),
            Some("volume") => {
                only(&["action", "volume_pct"])
                    && matches!(args["volume_pct"].as_u64(), Some(0..=100))
            }
            Some("seek") => {
                only(&["action", "position_ms"])
                    && matches!(args["position_ms"].as_i64(), Some(0..))
            }
            _ => false,
        },
        "download.pause" | "download.resume" | "download.cancel" | "download.status" => {
            only(&["job_id"]) && text("job_id")
        }
        _ => false,
    };
    valid.then_some(()).ok_or(InvalidArguments)
}

fn project(value: &Value, fields: &[&str]) -> Value {
    let mut out = json!({});
    for &field in fields {
        if let Some(v) = value.get(field) {
            if v.is_boolean() || v.is_number() || v.is_null() || v.as_str().is_some_and(safe_text) {
                out[field] = v.clone();
            }
        }
    }
    out
}

pub(super) fn job_snapshot(value: &Value, id: &str) -> Option<Value> {
    let job = if let Some(jobs) = value.get("jobs") {
        // Older Core replies contain every job on the device.
        jobs.as_array()?.iter().find(|job| job["job_id"] == id)?
    } else {
        value.get("download").unwrap_or(value)
    };
    if job.get("job_id").is_some_and(|jid| jid != id) {
        return None;
    }
    let mut snapshot = project(
        job,
        &[
            "state",
            "track_id",
            "title",
            "artist",
            "save_dir",
            "filename",
            "overwrite",
            "requested_quality",
            "actual_quality",
            "format",
            "include_lyric",
            "received_bytes",
            "offset_bytes",
            "total_bytes",
            "size_bytes",
            "saved_path",
            "final_path",
            "file_path",
            "verified_sha256",
            "sha256",
            "lyric_warning",
            "error_code",
            "quality",
            "file_sha256",
        ],
    );
    if snapshot.as_object()?.is_empty() {
        return None;
    }
    snapshot["job_id"] = json!(id);
    Some(snapshot)
}

pub(super) fn safe_result(action: &str, value: &Value, job_id: Option<&str>) -> Option<Value> {
    match action {
        "music.search" => {
            let candidates: Vec<_> = value
                .get("candidates")?
                .as_array()?
                .iter()
                .take(50)
                .filter_map(|item| {
                    let mut candidate = project(
                        item,
                        &[
                            "track_id",
                            "platform",
                            "song_id",
                            "title",
                            "artist",
                            "album",
                            "duration_ms",
                            "version_tag",
                            "is_original",
                            "source_name",
                        ],
                    );
                    candidate["track_id"].as_str()?;
                    let qualities: Vec<_> = item["qualities"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(16)
                        .map(|q| project(q, &["quality", "verified"]))
                        .collect();
                    candidate["qualities"] = json!(qualities);
                    Some(candidate)
                })
                .collect();
            Some(json!({ "candidates": candidates }))
        }
        "music.play" | "music.control" => {
            let fields = &[
                "status",
                "state",
                "engine",
                "session_id",
                "track_id",
                "title",
                "artist",
                "position_ms",
                "duration_ms",
                "volume_pct",
                "requested_quality",
                "actual_quality",
                "format",
                "bitrate_kbps",
                "quality_evidence",
            ];
            let mut out = project(value, fields);
            if let Some(playback) = value.get("playback").filter(|p| p.is_object()) {
                let playback = project(playback, fields);
                if !playback.as_object()?.is_empty() {
                    out["playback"] = playback;
                }
            }
            (!out.as_object()?.is_empty()).then_some(out)
        }
        _ => job_snapshot(value, job_id?),
    }
}
