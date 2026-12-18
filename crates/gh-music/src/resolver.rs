//! Recording-locked candidate resolution, attempt deduplication, quality ordering, and strict
//! lossless policy (`strict_quality`, Stage 4 M03 & M-T02).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::health::MusicHealthTracker;
use crate::integrity::AudioFormat;
use crate::quality::QualityTier;
use crate::track::MusicPlatform;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicActionKind {
    Play,
    Download,
}

/// Deduplicated attempt identity `(source_sha, platform, platform_track_id, quality, action)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AttemptKey {
    pub source_sha: String,
    pub platform: MusicPlatform,
    pub song_id: String,
    pub quality: QualityTier,
    pub action: MusicActionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionOffer {
    pub source_id: String,
    pub source_sha: String,
    pub source_priority: i32,
    pub platform: MusicPlatform,
    pub song_id: String,
    pub quality: QualityTier,
    pub format: AudioFormat,
    pub is_preview: bool,
    pub action_authorized: bool,
    pub stream_url: String,
    pub size_bytes: Option<u64>,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ResolveError {
    #[error("E_MUSIC_NO_SOURCE: 没有可用的音源或所需动作未授权")]
    NoSource,
    #[error("E_MUSIC_RESOLVE_FAILED: 严格无损模式下无可用完整无损音源")]
    StrictLosslessUnavailable,
    #[error("E_MUSIC_RESOLVE_FAILED: 所有候选均仅返回试听片段或解析失败")]
    AllCandidatesFailed,
}

/// Build the deduplicated quality fallback order for a requested quality tier.
/// When `strict_quality == true` and requested tier is lossless (`flac` or higher), lossy tiers
/// (`320k`, `192k`, `128k`) are strictly excluded so we NEVER silently downgrade (Stage 4 M03 #3 / M-T02).
pub fn quality_attempt_order(requested: QualityTier, strict_quality: bool) -> Vec<QualityTier> {
    if strict_quality && requested.is_lossless_or_above() {
        return vec![
            QualityTier::Master,
            QualityTier::AtmosPlus,
            QualityTier::Atmos,
            QualityTier::Hires,
            QualityTier::Flac,
        ]
        .into_iter()
        .filter(|q| *q >= QualityTier::Flac && *q <= requested || *q == requested)
        .collect();
    }
    let mut all = vec![
        QualityTier::Master,
        QualityTier::AtmosPlus,
        QualityTier::Atmos,
        QualityTier::Hires,
        QualityTier::Flac,
        QualityTier::K320,
        QualityTier::K192,
        QualityTier::K128,
    ];
    all.retain(|q| *q <= requested);
    if all.is_empty() {
        all.push(requested);
    }
    all
}

/// Select the best verified full-length candidate offer across multiple sources for the SAME recording
/// (Stage 4 M03 & M-T02).
pub fn select_best_offer<'a>(
    offers: &'a [ResolutionOffer],
    requested: QualityTier,
    strict_quality: bool,
    action: MusicActionKind,
    health: &MusicHealthTracker,
    tried: &mut HashSet<AttemptKey>,
) -> Result<&'a ResolutionOffer, ResolveError> {
    if offers.is_empty() {
        return Err(ResolveError::NoSource);
    }

    let mut eligible: Vec<&ResolutionOffer> = Vec::new();
    let mut had_lossy_only = false;

    for offer in offers {
        if !offer.action_authorized {
            continue;
        }
        if offer.is_preview {
            health.mark_track_preview_only(
                &offer.source_sha,
                offer.platform.as_str(),
                &offer.song_id,
            );
            continue;
        }
        if health.is_track_preview_excluded(
            &offer.source_sha,
            offer.platform.as_str(),
            &offer.song_id,
        ) {
            continue;
        }
        if health.is_in_cooldown(&offer.source_sha, offer.platform.as_str()) {
            continue;
        }
        if strict_quality && requested.is_lossless_or_above() && !offer.quality.is_lossless_or_above() {
            had_lossy_only = true;
            continue;
        }
        let key = AttemptKey {
            source_sha: offer.source_sha.clone(),
            platform: offer.platform,
            song_id: offer.song_id.clone(),
            quality: offer.quality,
            action,
        };
        if !tried.insert(key) {
            continue;
        }
        eligible.push(offer);
    }

    if eligible.is_empty() {
        if strict_quality && requested.is_lossless_or_above() && had_lossy_only {
            return Err(ResolveError::StrictLosslessUnavailable);
        }
        return Err(ResolveError::AllCandidatesFailed);
    }

    // Rank: highest quality tier first (capped by requested), then lowest priority number (higher priority),
    // then stable source_id tiebreaker.
    eligible.sort_by(|a, b| {
        b.quality
            .cmp(&a.quality)
            .then_with(|| a.source_priority.cmp(&b.source_priority))
            .then_with(|| a.source_id.cmp(&b.source_id))
    });

    Ok(eligible[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage4_mt02_three_source_preview_128k_flac_and_strict_lossless() {
        let health = MusicHealthTracker::new();
        let offers = vec![
            ResolutionOffer {
                source_id: "src_preview".into(),
                source_sha: "sha_1".into(),
                source_priority: 1,
                platform: MusicPlatform::Wy,
                song_id: "123".into(),
                quality: QualityTier::Flac,
                format: AudioFormat::Flac,
                is_preview: true,
                action_authorized: true,
                stream_url: "https://cdn.example/preview.flac".into(),
                size_bytes: Some(400_000),
                duration_ms: Some(30_000),
            },
            ResolutionOffer {
                source_id: "src_128k".into(),
                source_sha: "sha_2".into(),
                source_priority: 5,
                platform: MusicPlatform::Wy,
                song_id: "123".into(),
                quality: QualityTier::K128,
                format: AudioFormat::Mp3,
                is_preview: false,
                action_authorized: true,
                stream_url: "https://cdn.example/full_128.mp3".into(),
                size_bytes: Some(3_800_000),
                duration_ms: Some(240_000),
            },
            ResolutionOffer {
                source_id: "src_flac".into(),
                source_sha: "sha_3".into(),
                source_priority: 10,
                platform: MusicPlatform::Wy,
                song_id: "123".into(),
                quality: QualityTier::Flac,
                format: AudioFormat::Flac,
                is_preview: false,
                action_authorized: true,
                stream_url: "https://cdn.example/full.flac".into(),
                size_bytes: Some(28_000_000),
                duration_ms: Some(240_000),
            },
        ];

        // Default chooses full FLAC even though preview had higher priority
        let mut tried = HashSet::new();
        let best = select_best_offer(
            &offers,
            QualityTier::Flac,
            false,
            MusicActionKind::Play,
            &health,
            &mut tried,
        )
        .unwrap();
        assert_eq!(best.source_id, "src_flac");
        assert!(health.is_track_preview_excluded("sha_1", "wy", "123"));
        // Other tracks on sha_1 must NOT be banned
        assert!(!health.is_track_preview_excluded("sha_1", "wy", "999"));

        // Strict lossless fails instead of returning 128k when FLAC source is absent
        let lossy_only = vec![offers[1].clone()];
        let mut tried2 = HashSet::new();
        assert_eq!(
            select_best_offer(
                &lossy_only,
                QualityTier::Flac,
                true,
                MusicActionKind::Download,
                &health,
                &mut tried2,
            ),
            Err(ResolveError::StrictLosslessUnavailable)
        );
    }
}
