//! Per-source/platform health scoring, 429/5xx cooldowns, and single-track preview exclusion
//! (Stage 4 M03 #6: preview on one song excludes only that `(source, platform, track)`, never the whole source).

use std::collections::{HashMap, HashSet};
use std::sync::RwLock;

use gh_protocol::now_unix_ms;

#[derive(Debug, Clone, Default)]
pub struct SourcePlatformHealth {
    pub consecutive_failures: u32,
    pub cooldown_until_ms: i64,
    pub last_latency_ms: Option<u64>,
}

#[derive(Default)]
pub struct MusicHealthTracker {
    /// Keyed by `(source_sha, platform)`.
    health: RwLock<HashMap<(String, String), SourcePlatformHealth>>,
    /// Keyed by `(source_sha, platform, song_id)` — ephemeral single-track preview exclusion.
    preview_only: RwLock<HashSet<(String, String, String)>>,
}

impl MusicHealthTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_success(&self, source_sha: &str, platform: &str, latency_ms: u64) {
        let mut map = self.health.write().expect("health lock");
        let entry = map
            .entry((source_sha.to_owned(), platform.to_owned()))
            .or_default();
        entry.consecutive_failures = 0;
        entry.cooldown_until_ms = 0;
        entry.last_latency_ms = Some(latency_ms);
    }

    pub fn record_rate_limit(&self, source_sha: &str, platform: &str, retry_after_ms: i64) {
        let until = now_unix_ms() + retry_after_ms.clamp(5_000, 300_000);
        let mut map = self.health.write().expect("health lock");
        let entry = map
            .entry((source_sha.to_owned(), platform.to_owned()))
            .or_default();
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.cooldown_until_ms = entry.cooldown_until_ms.max(until);
    }

    pub fn record_server_error(&self, source_sha: &str, platform: &str) {
        let mut map = self.health.write().expect("health lock");
        let entry = map
            .entry((source_sha.to_owned(), platform.to_owned()))
            .or_default();
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        if entry.consecutive_failures >= 3 {
            let backoff_ms = (15_000i64 << (entry.consecutive_failures - 3).min(4)).min(300_000);
            entry.cooldown_until_ms = now_unix_ms() + backoff_ms;
        }
    }

    /// Exclude ONLY this specific `(source_sha, platform, song_id)` as preview-only without
    /// penalizing other tracks on the same source (Stage 4 M03 #6).
    pub fn mark_track_preview_only(&self, source_sha: &str, platform: &str, song_id: &str) {
        let mut previews = self.preview_only.write().expect("preview lock");
        if previews.len() >= 2048 { previews.clear(); }
        previews.insert((
            source_sha.to_owned(),
            platform.to_owned(),
            song_id.to_owned(),
        ));
    }

    pub fn is_track_preview_excluded(&self, source_sha: &str, platform: &str, song_id: &str) -> bool {
        self.preview_only
            .read()
            .expect("preview lock")
            .contains(&(source_sha.to_owned(), platform.to_owned(), song_id.to_owned()))
    }

    pub fn is_in_cooldown(&self, source_sha: &str, platform: &str) -> bool {
        let now = now_unix_ms();
        self.health
            .read()
            .expect("health lock")
            .get(&(source_sha.to_owned(), platform.to_owned()))
            .is_some_and(|h| h.cooldown_until_ms > now)
    }

    pub fn clear(&self) {
        self.health.write().expect("health lock").clear();
        self.preview_only.write().expect("preview lock").clear();
    }
}
