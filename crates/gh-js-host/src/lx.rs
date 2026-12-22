//! LX Music script metadata (`@name`, `@description`, `@version`, `@author`, `@homepage`)
//! and `globalThis.lx` event/capability declarations (Stage 4 M01).

use std::collections::BTreeMap;

use gh_protocol::MusicPlatformCaps;
use serde::{Deserialize, Serialize};

pub const LX_EVENT_INITED: &str = "inited";
pub const LX_EVENT_REQUEST: &str = "request";
pub const LX_EVENT_UPDATE_ALERT: &str = "updateAlert";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LxScriptMetadata {
    pub name: String,
    pub description: String,
    pub version: String,
    pub author: String,
    pub homepage: String,
    #[serde(default)]
    pub repository: String,
    #[serde(default)]
    pub update_url: String,
}

/// Extract `@name`, `@description`, `@version`, `@author`, `@homepage`, `@repository`, `@updateUrl` from the leading JS comment block.
pub fn parse_lx_header_metadata(script: &str) -> LxScriptMetadata {
    let mut meta = LxScriptMetadata::default();
    for line in script.lines().take(64) {
        let trimmed = line.trim().trim_start_matches("/*").trim_start_matches('*').trim();
        if let Some(val) = trimmed.strip_prefix("@name") {
            if meta.name.is_empty() {
                meta.name = val.trim().to_owned();
            }
        } else if let Some(val) = trimmed.strip_prefix("@description") {
            if meta.description.is_empty() {
                meta.description = val.trim().to_owned();
            }
        } else if let Some(val) = trimmed.strip_prefix("@version") {
            if meta.version.is_empty() {
                meta.version = val.trim().to_owned();
            }
        } else if let Some(val) = trimmed.strip_prefix("@author") {
            if meta.author.is_empty() {
                meta.author = val.trim().to_owned();
            }
        } else if let Some(val) = trimmed.strip_prefix("@homepage") {
            if meta.homepage.is_empty() {
                meta.homepage = val.trim().to_owned();
            }
        } else if let Some(val) = trimmed.strip_prefix("@repository") {
            if meta.repository.is_empty() {
                meta.repository = val.trim().to_owned();
            }
        } else if let Some(val) = trimmed
            .strip_prefix("@updateUrl")
            .or_else(|| trimmed.strip_prefix("@update_url"))
        {
            if meta.update_url.is_empty() {
                meta.update_url = val.trim().to_owned();
            }
        }
    }
    for field in [&mut meta.name,&mut meta.version,&mut meta.author,&mut meta.description,
        &mut meta.homepage,&mut meta.repository,&mut meta.update_url] {
        if let Some((index,_))=field.char_indices().nth(1024){field.truncate(index);}
    }
    meta
}

/// Static capability extractor for LX `send(EVENT_NAMES.inited, { sources: { ... } })` blocks
/// when running under the deterministic sandbox host.
pub fn extract_declared_sources(script: &str) -> BTreeMap<String, MusicPlatformCaps> {
    let mut out = BTreeMap::new();
    for platform in ["wy", "tx", "kg", "kw", "mg"] {
        let marker_dq = format!("\"{platform}\"");
        let marker_sq = format!("'{platform}'");
        let marker_bare = format!("{platform}:");
        let has_platform = script.contains(&marker_dq)
            || script.contains(&marker_sq)
            || script.contains(&marker_bare);
        if !has_platform {
            continue;
        }
        let mut actions = vec!["musicUrl".to_owned()];
        if script.contains("musicSearch") {
            actions.push("musicSearch".to_owned());
        }
        if script.contains("'lyric'") || script.contains("\"lyric\"") {
            actions.push("lyric".to_owned());
        }
        if script.contains("'pic'") || script.contains("\"pic\"") {
            actions.push("pic".to_owned());
        }
        let mut qualitys = Vec::new();
        for q in ["128k", "192k", "320k", "flac", "flac24bit", "hires", "master", "atmos"] {
            if script.contains(q) {
                qualitys.push(q.to_owned());
            }
        }
        if qualitys.is_empty() {
            qualitys.extend(["128k".to_owned(), "320k".to_owned(), "flac".to_owned()]);
        }
        out.insert(
            platform.to_owned(),
            MusicPlatformCaps { actions, qualitys },
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lx_header_and_declared_capabilities() {
        let script = r#"
/**
 * @name 测试音源
 * @description 仅 musicUrl
 * @version 1.2.0
 * @author tester
 * @homepage https://example.com
 */
globalThis.lx.send(lx.EVENT_NAMES.inited, {
  sources: {
    wy: { actions: ['musicUrl'], qualitys: ['128k', '320k', 'flac'] },
    tx: { actions: ['musicUrl'], qualitys: ['128k', 'flac'] }
  }
});
"#;
        let meta = parse_lx_header_metadata(script);
        assert_eq!(meta.name, "测试音源");
        assert_eq!(meta.version, "1.2.0");
        let caps = extract_declared_sources(script);
        assert!(caps.contains_key("wy"));
        assert!(caps.contains_key("tx"));
        assert!(!caps["wy"].actions.contains(&"musicSearch".to_owned()));
    }
}
