//! Music source sync, verification, TTS sync, and audio playback wire types.
//! Mirrors `proto/music.go` and `proto/audio_args.go` with exact hash compatibility.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::{sha256_hex, to_go_compat_json};

pub const MAX_MUSIC_SCRIPT: usize = 1 << 20;
pub const MAX_MUSIC_SOURCES: usize = 16;

/// Controller, Core and MCP share one execution budget per music action.
pub fn music_action_timeout_ms(action:&str)->i64 {
    match action {
        "music.play"=>120_000,
        "music.download"|"download.resume"=>180_000,
        _=>30_000,
    }
}
pub const MAX_MUSIC_FRAME: usize = 7 << 20;
pub const MAX_MUSIC_VERIFY_REPORT: usize = 256 << 10;
pub const MAX_SPEECH_TOOL_ARGS_SIZE: usize = 640 << 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicPlatformCaps {
    #[serde(rename = "actions", default, deserialize_with = "crate::deserialize_null_default")]
    pub actions: Vec<String>,
    #[serde(rename = "qualitys", default, deserialize_with = "crate::deserialize_null_default")]
    pub qualitys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicUpdateAlert {
    #[serde(rename = "log")]
    pub log: String,
    #[serde(rename = "update_url", default, skip_serializing_if = "String::is_empty")]
    pub update_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicSourceItem {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "version")]
    pub version: String,
    #[serde(rename = "priority")]
    pub priority: i32,
    #[serde(rename = "sha256")]
    pub sha256: String,
    #[serde(rename = "script", default, skip_serializing_if = "String::is_empty")]
    pub script: String,
    #[serde(rename = "fetch_url", default, skip_serializing_if = "String::is_empty")]
    pub fetch_url: String,
    #[serde(rename = "verified_platforms", default, skip_serializing_if = "Vec::is_empty")]
    pub verified_platforms: Vec<String>,
    #[serde(rename = "failed_platforms", default, skip_serializing_if = "Vec::is_empty")]
    pub failed_platforms: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicSourceSyncPayload {
    #[serde(rename = "operation_id")]
    pub operation_id: String,
    #[serde(rename = "bundle_hash")]
    pub bundle_hash: String,
    #[serde(rename = "sources", default, deserialize_with = "crate::deserialize_null_default")]
    pub sources: Vec<MusicSourceItem>,
    #[serde(rename = "proxy_url", default, skip_serializing_if = "String::is_empty")]
    pub proxy_url: String,
    #[serde(rename = "allowed_hosts", default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicSourceVerifyPayload {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "script")]
    pub script: String,
    #[serde(rename = "platforms", default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
    #[serde(rename = "check_lossless")]
    pub check_lossless: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MusicSourceVerifyReply {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "report", default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Box<RawValue>>,
    #[serde(rename = "error", default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedMusicSourceStatus {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "sha256")]
    pub sha256: String,
    #[serde(rename = "state")]
    pub state: String,
    #[serde(rename = "init_ms")]
    pub init_ms: i64,
    #[serde(rename = "sources", default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, MusicPlatformCaps>,
    #[serde(rename = "update_alert", default, skip_serializing_if = "Option::is_none")]
    pub update_alert: Option<MusicUpdateAlert>,
    #[serde(rename = "error", default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicSourceSyncResultPayload {
    #[serde(rename = "operation_id")]
    pub operation_id: String,
    #[serde(rename = "applied_bundle_hash")]
    pub applied_bundle_hash: String,
    #[serde(rename = "state")]
    pub state: String,
    #[serde(rename = "detail")]
    pub detail: String,
    #[serde(rename = "loaded_sources", default, deserialize_with = "crate::deserialize_null_default")]
    pub loaded_sources: Vec<LoadedMusicSourceStatus>,
    #[serde(rename = "applied_at")]
    pub applied_at: i64,
}

/// Field order MUST match `proto.TTSConfigSyncPayload` in `proto/music.go` for exact SHA-256 hash parity!
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsConfigSyncPayload {
    #[serde(rename = "config_sha256")]
    pub config_sha256: String,
    #[serde(rename = "provider")]
    pub provider: String,
    #[serde(rename = "voice")]
    pub voice: String,
    #[serde(rename = "rate")]
    pub rate: String,
    #[serde(rename = "pitch")]
    pub pitch: String,
    #[serde(rename = "volume_pct")]
    pub volume_pct: i32,
    #[serde(rename = "music_policy")]
    pub music_policy: String,
    #[serde(rename = "marquee_mode")]
    pub marquee_mode: String,
    #[serde(rename = "edge_endpoint")]
    pub edge_endpoint: String,
    #[serde(rename = "edge_client_token")]
    pub edge_client_token: String,
    #[serde(rename = "edge_chromium_ver")]
    pub edge_chromium_ver: String,
    #[serde(rename = "edge_sec_gec_ver")]
    pub edge_sec_gec_ver: String,
    #[serde(rename = "proxy_url", default, skip_serializing_if = "String::is_empty")]
    pub proxy_url: String,
}

impl TtsConfigSyncPayload {
    /// Compute canonical SHA-256 matching Go's `(TTSConfigSyncPayload).Hash()`.
    /// Clears `config_sha256` to `""`, marshals in exact Go struct field order with HTML escaping.
    pub fn compute_hash(&self) -> String {
        let mut copy = self.clone();
        copy.config_sha256.clear();
        let bytes = to_go_compat_json(&copy).expect("TtsConfigSyncPayload always serializes");
        sha256_hex(&bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsSyncResult {
    #[serde(rename = "config_sha256")]
    pub config_sha256: String,
    #[serde(rename = "error", default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Compute canonical bundle digest matching `proto.MusicBundleHash`.
///
/// Sorts items by `(priority, id)`, formats each line as `"{id}:{sha256}:{priority}\n"`,
/// and returns lowercase hex SHA-256. Empty slice returns `""`.
pub fn music_bundle_hash(items: &[MusicSourceItem]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut ordered: Vec<&MusicSourceItem> = items.iter().collect();
    ordered.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
    let mut buf = String::new();
    for item in ordered {
        buf.push_str(&item.id);
        buf.push(':');
        buf.push_str(&item.sha256);
        buf.push(':');
        buf.push_str(&item.priority.to_string());
        buf.push('\n');
    }
    sha256_hex(buf.as_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSubtitle {
    #[serde(rename = "start_ms")]
    pub start_ms: i64,
    #[serde(rename = "end_ms")]
    pub end_ms: i64,
    #[serde(rename = "text")]
    pub text: String,
}

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPlay {
    #[serde(rename = "channel")]
    pub channel: String,
    #[serde(rename = "session_id")]
    pub session_id: String,
    #[serde(rename = "chunk_index")]
    pub chunk_index: i32,
    #[serde(rename = "revision", default, skip_serializing_if = "is_zero_i32")]
    pub revision: i32,
    #[serde(rename = "total_chunks")]
    pub total_chunks: i32,
    #[serde(rename = "stream_url")]
    pub stream_url: String,
    #[serde(rename = "mime_type")]
    pub mime_type: String,
    #[serde(rename = "title")]
    pub title: String,
    #[serde(rename = "artist", default, skip_serializing_if = "String::is_empty")]
    pub artist: String,
    #[serde(rename = "subtitle")]
    pub subtitle: String,
    #[serde(rename = "badge_label")]
    pub badge_label: String,
    #[serde(rename = "voice", default, skip_serializing_if = "String::is_empty")]
    pub voice: String,
    #[serde(rename = "volume_pct")]
    pub volume_pct: i32,
    #[serde(rename = "duration_ms")]
    pub duration_ms: i64,
    #[serde(rename = "music_policy")]
    pub music_policy: String,
    #[serde(rename = "marquee_mode")]
    pub marquee_mode: String,
    #[serde(rename = "subtitles", default, deserialize_with = "crate::deserialize_null_default")]
    pub subtitles: Vec<AudioSubtitle>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioState {
    #[serde(rename = "channel")]
    pub channel: String,
    #[serde(rename = "session_id")]
    pub session_id: String,
    #[serde(rename = "chunk_index")]
    pub chunk_index: i32,
    #[serde(rename = "revision", default, skip_serializing_if = "is_zero_i32")]
    pub revision: i32,
    #[serde(rename = "state")]
    pub state: String,
    #[serde(rename = "reason")]
    pub reason: String,
    #[serde(rename = "position_ms")]
    pub position_ms: i64,
    #[serde(rename = "duration_ms")]
    pub duration_ms: i64,
    #[serde(rename = "volume_pct")]
    pub volume_pct: i32,
    #[serde(rename = "error")]
    pub error: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_bundle_hash_is_empty_string() {
        assert_eq!(music_bundle_hash(&[]), "");
    }

    #[test]
    fn bundle_hash_sorts_by_priority_then_id() {
        let a = MusicSourceItem {
            id: "src_b".into(),
            name: "B".into(),
            version: "1".into(),
            priority: 100,
            sha256: "bbbb".into(),
            script: String::new(),
            fetch_url: String::new(),
            verified_platforms: vec![],
            failed_platforms: vec![],
        };
        let b = MusicSourceItem {
            id: "src_a".into(),
            name: "A".into(),
            version: "1".into(),
            priority: 100,
            sha256: "aaaa".into(),
            script: String::new(),
            fetch_url: String::new(),
            verified_platforms: vec![],
            failed_platforms: vec![],
        };
        let c = MusicSourceItem {
            id: "src_z".into(),
            name: "Z".into(),
            version: "1".into(),
            priority: 10,
            sha256: "zzzz".into(),
            script: String::new(),
            fetch_url: String::new(),
            verified_platforms: vec![],
            failed_platforms: vec![],
        };
        let expected_input = "src_z:zzzz:10\nsrc_a:aaaa:100\nsrc_b:bbbb:100\n";
        assert_eq!(
            music_bundle_hash(&[a.clone(), b.clone(), c.clone()]),
            sha256_hex(expected_input.as_bytes())
        );
        assert_eq!(
            music_bundle_hash(&[c, b, a]),
            sha256_hex(expected_input.as_bytes())
        );
    }

    #[test]
    fn tts_hash_clears_sha_and_escapes_html_like_go() {
        let cfg = TtsConfigSyncPayload {
            config_sha256: "stale-hash".into(),
            provider: "edge_tts".into(),
            voice: "zh-CN-XiaoxiaoNeural".into(),
            rate: "+0%".into(),
            pitch: "+0Hz".into(),
            volume_pct: 80,
            music_policy: "duck".into(),
            marquee_mode: "flash_then_banner".into(),
            edge_endpoint: "wss://speech.example/v1?a=1&b=<tag>".into(),
            edge_client_token: "tok".into(),
            edge_chromium_ver: "130.0.0.0".into(),
            edge_sec_gec_ver: "1-130.0.0.0".into(),
            proxy_url: String::new(),
        };
        let expected_json = r#"{"config_sha256":"","provider":"edge_tts","voice":"zh-CN-XiaoxiaoNeural","rate":"+0%","pitch":"+0Hz","volume_pct":80,"music_policy":"duck","marquee_mode":"flash_then_banner","edge_endpoint":"wss://speech.example/v1?a=1\u0026b=\u003ctag\u003e","edge_client_token":"tok","edge_chromium_ver":"130.0.0.0","edge_sec_gec_ver":"1-130.0.0.0"}"#;
        assert_eq!(cfg.compute_hash(), sha256_hex(expected_json.as_bytes()));
    }
}
