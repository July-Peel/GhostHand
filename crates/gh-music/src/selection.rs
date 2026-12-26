//! A single ordered sequence of LX attempts shared by playback and persistent downloads.
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use gh_js_host::{
    extract_headers_from_json, is_trial_audio_url, run_dynamic_lx_request, JsExecutionLimits,
    LxUrlRequest,
};
use serde_json::Value;
use tokio::time::{timeout, Instant};

use crate::{
    artists_compatible, core_title, detect_version_tag, durations_compatible_strict,
    quality_attempt_order, ActiveMusicSource, MediaError, MusicHealthTracker, MusicPlatform,
    QualityTier, RegistrySnapshot, ResolvedAudioUrl, RustMediaEngine,
};

/// Identifies a previously failed `(source, platform, song_id, optional quality)` choice so
/// playback failover / retry never picks the exact same broken combination again (Go `musicSelection.reject`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExcludedChoice {
    pub source_sha: String,
    pub platform: String,
    pub song_id: String,
    /// `None` excludes all qualities for this `(source_sha, platform, song_id)` (e.g. preview-only).
    pub quality: Option<QualityTier>,
}

struct Attempt<'a> {
    source: &'a ActiveMusicSource,
    platform: &'a str,
    quality: QualityTier,
    alias: &'a str,
    cooling: bool,
    rank: u8,
}

pub struct AudioChoice<'a> {
    pub source: &'a ActiveMusicSource,
    pub platform: &'a str,
    pub song_id: String,
    pub music_info: Value,
    pub resolved: ResolvedAudioUrl,
    pub failover_reason: Option<String>,
    started: Instant,
}

impl AudioChoice<'_> {
    pub fn success(&self, health: &MusicHealthTracker) {
        health.record_success(
            &self.source.sha256,
            self.platform,
            self.started.elapsed().as_millis() as u64,
        );
    }

    pub fn failure(&self, health: &MusicHealthTracker, code: &str) {
        match code {
            "E_MUSIC_TRIAL" => {
                health.mark_track_preview_only(&self.source.sha256, self.platform, &self.song_id)
            }
            "E_MUSIC_RATE_LIMIT" => {
                health.record_rate_limit(&self.source.sha256, self.platform, 60_000)
            }
            _ => health.record_server_error(&self.source.sha256, self.platform),
        }
    }
}

pub struct AudioSelection<'a> {
    record: &'a Value,
    direct: &'a str,
    requested: QualityTier,
    strict_quality: bool,
    excluded: Vec<ExcludedChoice>,
    attempts: VecDeque<Attempt<'a>>,
    remaining: HashMap<(&'a str, &'a str), Duration>,
    recordings: HashMap<&'a str, Option<(String, Value)>>,
    seen: HashSet<String>,
    failed_attempts: u32,
    deadline: Instant,
}

impl<'a> AudioSelection<'a> {
    pub fn new(
        snapshot: &'a RegistrySnapshot,
        health: &MusicHealthTracker,
        record: &'a Value,
        requested: QualityTier,
    ) -> Result<Self, MediaError> {
        Self::new_with_options(snapshot, health, record, requested, false, &[])
    }

    pub fn new_with_options(
        snapshot: &'a RegistrySnapshot,
        health: &MusicHealthTracker,
        record: &'a Value,
        requested: QualityTier,
        strict_quality: bool,
        excluded: &[ExcludedChoice],
    ) -> Result<Self, MediaError> {
        let direct = record["platform"]
            .as_str()
            .ok_or(MediaError::InvalidArguments)?;
        let mut attempts = Vec::new();
        let order = quality_attempt_order(requested, strict_quality);
        let mut had_lossy_only = false;
        for source in &snapshot.sources {
            for (p, caps) in &source.capabilities {
                let platform = p.as_str();
                if MusicPlatform::from_wire(platform).is_none()
                    || !caps.actions.iter().any(|a| a == "musicUrl")
                {
                    continue;
                }
                let cooling = health.is_in_cooldown(&source.sha256, platform);
                let rank = if source.failed_platforms.contains(p) {
                    2
                } else if source.verified_platforms.contains(p) {
                    0
                } else {
                    1
                };
                if strict_quality
                    && requested.is_lossless_or_above()
                    && !caps.qualitys.is_empty()
                    && !caps
                        .qualitys
                        .iter()
                        .filter_map(|q| QualityTier::from_wire(q))
                        .any(|q| q.is_lossless_or_above())
                {
                    had_lossy_only = true;
                }
                let mut lossless = false;
                for &quality in &order {
                    let alias = if caps.qualitys.is_empty() {
                        quality.as_str()
                    } else {
                        let Some(name) = caps
                            .qualitys
                            .iter()
                            .find(|q| QualityTier::from_wire(q) == Some(quality))
                        else {
                            continue;
                        };
                        name.as_str()
                    };
                    if quality.is_lossless_or_above() {
                        if lossless && quality != QualityTier::Flac {
                            continue;
                        }
                        lossless = true;
                    }
                    attempts.push(Attempt {
                        source,
                        platform,
                        quality,
                        alias,
                        cooling,
                        rank,
                    });
                }
            }
        }
        if attempts.is_empty() {
            return Err(
                if strict_quality && requested.is_lossless_or_above() && had_lossy_only {
                    MediaError::StrictLosslessUnavailable
                } else {
                    MediaError::NoSource
                },
            );
        }
        attempts.sort_by_key(|a| {
            let tier = match a.quality {
                QualityTier::K128 => 2,
                QualityTier::K192 | QualityTier::K320 => 1,
                _ => 0,
            };
            (
                a.cooling,
                tier,
                a.rank,
                a.platform != direct,
                a.source.priority,
            )
        });
        let mut recordings = HashMap::new();
        recordings.insert(
            direct,
            Some((
                record["song_id"].as_str().unwrap_or_default().into(),
                record.get("identity").unwrap_or(record).clone(),
            )),
        );
        Ok(Self {
            record,
            direct,
            requested,
            strict_quality,
            excluded: excluded.to_vec(),
            attempts: attempts.into(),
            remaining: HashMap::new(),
            recordings,
            seen: HashSet::new(),
            failed_attempts: 0,
            deadline: Instant::now() + Duration::from_secs(75),
        })
    }

    pub fn has_more(&self) -> bool {
        !self.attempts.is_empty() && Instant::now() < self.deadline
    }

    pub async fn next(
        &mut self,
        engine: &RustMediaEngine,
        health: &MusicHealthTracker,
    ) -> Result<AudioChoice<'a>, MediaError> {
        while let Some(a) = self.attempts.pop_front() {
            if Instant::now() >= self.deadline {
                return Err(MediaError::Timeout);
            }
            if !self.recordings.contains_key(a.platform) {
                let budget = self
                    .deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(4));
                let alt = timeout(budget, engine.alternate_recording(self.record, a.platform))
                    .await
                    .ok()
                    .flatten();
                self.recordings.insert(a.platform, alt);
            }
            let Some(Some((song, info))) = self.recordings.get(a.platform) else {
                continue;
            };
            let sha = a.source.sha256.as_str();
            if self.excluded.iter().any(|ex| {
                ex.source_sha == sha
                    && ex.platform == a.platform
                    && ex.song_id == *song
                    && (ex.quality.is_none() || ex.quality == Some(a.quality))
            }) {
                continue;
            }
            if health.is_track_preview_excluded(sha, a.platform, song) {
                continue;
            }
            let left = self
                .remaining
                .entry((sha, a.platform))
                .or_insert(Duration::from_secs(if a.cooling { 8 } else { 16 }));
            if left.is_zero() {
                continue;
            }
            let started = Instant::now();
            let budget = (*left)
                .min(Duration::from_secs(8))
                .min(self.deadline.saturating_duration_since(started));
            let request = LxUrlRequest {
                platform: a.platform.into(),
                action: "musicUrl".into(),
                quality: a.alias.into(),
                music_info: info.clone(),
            };
            let result = timeout(
                budget,
                run_dynamic_lx_request(
                    &a.source.script,
                    &request,
                    &engine.policy,
                    &JsExecutionLimits::default(),
                    Default::default(),
                ),
            )
            .await;
            *left = left.saturating_sub(started.elapsed());
            let Ok(Ok(value)) = result else {
                self.failed_attempts += 1;
                if left.is_zero() {
                    health.record_rate_limit(sha, a.platform, 300_000);
                } else if result.is_err() {
                    health.record_server_error(sha, a.platform);
                }
                continue;
            };
            let Some(raw) = value.as_str().or_else(|| value["url"].as_str()) else {
                self.failed_attempts += 1;
                continue;
            };
            let Ok(url) = engine.policy.validate_url(raw.trim()) else {
                self.failed_attempts += 1;
                continue;
            };
            if is_trial_audio_url(url.as_str()) {
                self.failed_attempts += 1;
                health.mark_track_preview_only(sha, a.platform, song);
                continue;
            }
            if !self
                .seen
                .insert(gh_protocol::sha256_hex(url.as_str().as_bytes()))
            {
                continue;
            }
            let headers = extract_headers_from_json(&value);
            let mut reasons = Vec::new();
            if a.platform != self.direct {
                reasons.push(format!("已跨平台切换至 {}", a.platform));
            }
            if a.quality < self.requested {
                reasons.push(format!(
                    "音质从 {} 降级为 {}",
                    self.requested.as_str(),
                    a.quality.as_str()
                ));
            }
            if self.failed_attempts > 0 || !self.excluded.is_empty() {
                reasons.push(format!("已自动避开不可用候选，由 {} 提供", a.source.name));
            }
            let failover_reason = (!reasons.is_empty()).then(|| reasons.join("；"));
            return Ok(AudioChoice {
                source: a.source,
                platform: a.platform,
                song_id: song.clone(),
                music_info: info.clone(),
                failover_reason,
                started,
                resolved: ResolvedAudioUrl {
                    url: url.to_string(),
                    headers,
                    quality: a.quality,
                    source_id: a.source.id.clone(),
                },
            });
        }
        Err(if self.strict_quality && self.requested.is_lossless_or_above() {
            MediaError::StrictLosslessUnavailable
        } else {
            MediaError::DownloadFailed
        })
    }
}

impl RustMediaEngine {
    // A native identifier from one catalog must never be passed to another platform.
    async fn alternate_recording(&self, record: &Value, platform: &str) -> Option<(String, Value)> {
        let title = record["title"].as_str()?.trim();
        let artist = record["artist"].as_str()?.trim();
        let duration = record["duration_ms"].as_u64()?;
        if title.is_empty() || artist.is_empty() || duration == 0 {
            return None;
        }
        let text = format!("{title} {artist}");
        if text.chars().count() > 200 {
            return None;
        }
        let tag = detect_version_tag(title, artist, record["album"].as_str().unwrap_or_default());
        let want_title = core_title(title);
        let items = self
            .search_single_platform(MusicPlatform::from_wire(platform)?, &text, 1, 15)
            .await
            .ok()?;
        let (track, info) = items
            .into_iter()
            .filter(|(track, _)| {
                core_title(&track.title) == want_title
                    && artists_compatible(artist, &track.artist)
                    && track.version_tag == tag
                    && track
                        .duration_ms
                        .is_some_and(|n| n > 0 && durations_compatible_strict(n, duration))
            })
            .min_by_key(|(track, _)| track.duration_ms.unwrap_or_default().abs_diff(duration))?;
        Some((track.song_id, info.to_lx_music_info()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gh_protocol::MusicPlatformCaps;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn make_source(id: &str, sha: &str, priority: i32, qualities: &[&str]) -> ActiveMusicSource {
        let mut caps = BTreeMap::new();
        caps.insert(
            "wy".into(),
            MusicPlatformCaps {
                actions: vec!["musicUrl".into()],
                qualitys: qualities.iter().map(|s| (*s).to_owned()).collect(),
            },
        );
        ActiveMusicSource {
            id: id.into(),
            name: id.into(),
            version: "1.0.0".into(),
            priority,
            sha256: sha.into(),
            script: String::new(),
            capabilities: caps,
            verified_platforms: Vec::new(),
            failed_platforms: Vec::new(),
        }
    }

    #[test]
    fn strict_quality_rejects_lossy_only_sources() {
        let snap = RegistrySnapshot {
            generation: 1,
            bundle_hash: "h".into(),
            sources: vec![make_source("lossy_src", "sha_lossy", 1, &["128k", "320k"])],
            proxy_url: String::new(),
            allowed_hosts: Vec::new(),
        };
        let health = MusicHealthTracker::new();
        let rec = json!({"platform": "wy", "song_id": "123", "title": "测试", "artist": "歌手"});
        let err = AudioSelection::new_with_options(&snap, &health, &rec, QualityTier::Flac, true, &[])
            .err()
            .expect("strict lossless must reject lossy-only source");
        assert!(matches!(err, MediaError::StrictLosslessUnavailable));

        // Non-strict allows graceful fallback to 320k/128k
        assert!(AudioSelection::new_with_options(&snap, &health, &rec, QualityTier::Flac, false, &[]).is_ok());
    }
}
