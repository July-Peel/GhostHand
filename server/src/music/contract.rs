//! Allowed Web arguments and safe projection of untrusted music replies.
use serde_json::{json, Value};

use super::requests::MusicRequestError;

fn safe_text(s: &str) -> bool {
    s.len() <= 1024 && !s.contains("://") && !s.chars().any(char::is_control)
}

pub(super) fn validate(
    action: &str,
    args: &Value,
    options: Option<&Value>,
    strict_quality_supported: bool,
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
            if strict == true && !strict_quality_supported {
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
        "music.search" | "music.play" | "music.download" | "music.control" => {
            if fields
                .values()
                .filter_map(Value::as_str)
                .any(|s| !safe_text(s))
                || (fields.contains_key("platform")
                    && !platform
                    && !(args["platform"] == "all" && text("keyword")))
            {
                return Err(InvalidArguments);
            }
            let mut canonical = args.clone();
            if matches!(action, "music.play" | "music.download") {
                if fields.get("album").is_some_and(|v| !v.is_string()) {
                    return Err(InvalidArguments);
                }
                canonical.as_object_mut().unwrap().remove("album");
                // Legacy Web clients may submit a catalog ID without a display title.
                if platform && text("song_id") && !fields.contains_key("title") {
                    canonical["title"] = args["song_id"].clone();
                }
                for key in ["path", "save_dir"] {
                    if let Some(path) = args[key].as_str() {
                        if path.starts_with('\\')
                            || path.starts_with("//")
                            || path.split(['/', '\\']).any(|p| p == "..")
                        {
                            return Err(InvalidArguments);
                        }
                    }
                }
            }
            if action == "music.control" {
                let allowed = match args["action"].as_str() {
                    Some("pause" | "resume" | "stop" | "status") => only(&["action"]),
                    Some("volume") => only(&["action", "volume_pct"]),
                    Some("seek") => only(&["action", "position_ms"]),
                    Some("marquee") => only(&["action", "marquee_mode"]),
                    _ => false,
                };
                if !allowed {
                    return Err(InvalidArguments);
                }
            }
            gh_music::validate_audio_args(action, canonical.to_string().as_bytes()).is_ok()
        }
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
            "lyric_path",
            "resolved_by_source",
            "lyric_warning",
            "error_code",
            "quality",
            "file_sha256",
        ],
    );
    if snapshot.as_object()?.is_empty() {
        return None;
    }
    if matches!(snapshot["state"].as_str(),Some("completed"|"succeeded")) {
        let path=["final_path","file_path","saved_path"].iter().any(|k|snapshot[*k].as_str().is_some_and(|s|!s.trim().is_empty()));
        let digest=["verified_sha256","file_sha256","sha256"].iter().any(|k|snapshot[*k].as_str()
            .is_some_and(|s|s.len()==64 && s.bytes().all(|b|b.is_ascii_hexdigit())));
        let size=["size_bytes","received_bytes","offset_bytes"].iter().find_map(|k|snapshot[*k].as_u64()).unwrap_or_default();
        if !path || !digest || size==0 || snapshot["total_bytes"].as_u64().is_some_and(|total|total!=size){
            return None;
        }
    }
    snapshot["job_id"] = json!(id);
    Some(snapshot)
}

pub(super) fn safe_result(action: &str, value: &Value, job_id: Option<&str>) -> Option<Value> {
    match action {
        "music.search" => {
            let candidates: Vec<_> = value
                .get("candidates")
                .or_else(|| value.get("tracks"))?
                .as_array()?
                .iter()
                .take(30)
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
                    for field in ["track_id", "title", "platform"] {
                        candidate[field].as_str().filter(|s| !s.is_empty())?;
                    }
                    for field in ["artist", "album"] {
                        if !candidate[field].is_string() {
                            candidate[field] = json!("");
                        }
                    }
                    let qualities: Vec<_> = item["qualities"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(16)
                        .filter_map(|q| {
                            let name = q["quality"].as_str().or_else(|| q.as_str())?;
                            let name = gh_music::QualityTier::from_wire(name)?.as_str();
                            Some(json!({"quality":name, "verified":q["verified"] == true}))
                        })
                        .collect();
                    if let Some(pic) = item["pic"].as_str().filter(|s| {
                        (s.starts_with("https://") || s.starts_with("http://"))
                            && s.len() <= 1024
                            && !s.chars().any(char::is_control)
                    }) {
                        candidate["pic"] = json!(pic);
                    }
                    candidate["qualities"] = json!(qualities);
                    Some(candidate)
                })
                .collect();
            let sources: Vec<_> = value["active_sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|s| safe_text(s))
                .take(32)
                .collect();
            let mut result = project(value, &["keyword", "page", "limit"]);
            let errors:Vec<_>=value["partial_errors"].as_array().into_iter().flatten().take(5)
                .filter_map(|row|{
                    let platform=row["platform"].as_str()?;
                    if !matches!(platform,"wy"|"kg"|"mg"|"tx"|"kw"|"all"){return None;}
                    let error=row["error"].as_str().filter(|s|safe_text(s))?;
                    Some(json!({"platform":platform,"error":error}))
                }).collect();
            result["partial_errors"]=Value::Array(errors);
            result["active_sources"] = json!(sources);
            result["total"] = json!(value["total"].as_u64().unwrap_or(candidates.len() as u64));
            result["tracks"] = json!(candidates);
            result["candidates"] = Value::Array(candidates);
            Some(result)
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
                "has_lyric",
                "save_state",
                "saved_path",
                "marquee_mode",
                "platform",
                "resolved_by_source",
                "size_bytes",
                "bitrate_kbps",
                "quality_evidence",
                "failover_reason",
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
