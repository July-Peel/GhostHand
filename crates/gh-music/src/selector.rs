//! 统一音乐选择器校验与解析逻辑：严格检查互斥字段并区分播放与下载允许的选择器范围（对齐 G04）。

use serde_json::Value;

use crate::selector_models::MusicSelector;

/// 从 JSON 参数对象解析统一 `MusicSelector`，当 `allow_local_path == false`（如下载）时显式拒绝 `path`。
pub fn parse_music_selector(
    args: &Value,
    allow_local_path: bool,
) -> Result<MusicSelector, &'static str> {
    let track_id = args
        .get("track_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let keyword = args
        .get("keyword")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let platform = args
        .get("platform")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let song_id = args
        .get("song_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let local_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let selector_count = usize::from(track_id.is_some())
        + usize::from(keyword.is_some())
        + usize::from(song_id.is_some())
        + usize::from(local_path.is_some());

    if selector_count == 0 {
        return Err("E_TOOL_ARGUMENTS");
    }
    if selector_count > 1 {
        return Err("E_TOOL_ARGUMENTS");
    }

    if let Some(p) = local_path {
        if !allow_local_path {
            return Err("E_TOOL_ARGUMENTS");
        }
        return Ok(MusicSelector::LocalPath { path: p.to_owned() });
    }
    if let Some(tid) = track_id {
        return Ok(MusicSelector::TrackId {
            track_id: tid.to_owned(),
        });
    }
    if let Some(kw) = keyword {
        if kw.chars().count() > 200 {
            return Err("E_TOOL_ARGUMENTS");
        }
        return Ok(MusicSelector::Keyword {
            keyword: kw.to_owned(),
            platform: platform.map(str::to_owned),
        });
    }
    let Some(plat) = platform else {
        return Err("E_TOOL_ARGUMENTS");
    };
    if !matches!(plat, "wy" | "tx" | "kg" | "kw" | "mg") {
        return Err("E_TOOL_ARGUMENTS");
    }
    let title = args
        .get("title")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or("E_TOOL_ARGUMENTS")?;
    Ok(MusicSelector::PlatformSong {
        platform: plat.to_owned(),
        song_id: song_id.unwrap().to_owned(),
        title: Some(title),
        artist: args
            .get("artist")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// 校验播放允许本地路径、下载拒绝本地路径以及互斥字段检查。
    #[test]
    fn music_selector_enforces_mutual_exclusion_and_download_boundary() {
        assert!(parse_music_selector(&json!({"path": "C:/Music/a.flac"}), true).is_ok());
        assert!(parse_music_selector(&json!({"path": "C:/Music/a.flac"}), false).is_err());
        assert!(
            parse_music_selector(&json!({"track_id": "trk_wy_1", "keyword": "晴天"}), true)
                .is_err()
        );
        assert!(parse_music_selector(&json!({"platform": "wy", "song_id": "12345"}), false).is_err());
        assert_eq!(
            parse_music_selector(
                &json!({"platform": "wy", "song_id": "12345", "title": "海岸"}),
                false
            )
            .unwrap(),
            MusicSelector::PlatformSong {
                platform: "wy".into(),
                song_id: "12345".into(),
                title: Some("海岸".into()),
                artist: None,
            }
        );
    }
}
