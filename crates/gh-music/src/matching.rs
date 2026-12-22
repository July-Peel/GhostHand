//! Track title/artist normalization, version tag detection, duration tolerance, and multi-platform
//! candidate ranking with first-page diversity (Stage 4 M02 & M08.2).

use std::collections::{HashMap, HashSet};

use unicode_normalization::UnicodeNormalization;

use crate::intent::SearchIntent;
use crate::track::{MusicPlatform, TrackCandidate, VersionTag};

/// Legacy duration match tolerance (15 seconds).
pub const LEGACY_DURATION_TOLERANCE_MS: u64 = 15_000;

/// Normalize text with NFKC (fullwidth -> halfwidth), basic traditional->simplified folding,
/// and lowercase whitespace compaction.
pub fn normalize_text(input: &str) -> String {
    let folded: String = input
        .nfkc()
        .map(fold_common_traditional_han)
        .collect();
    folded
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn fold_common_traditional_han(c: char) -> char {
    match c {
        '愛' => '爱',
        '後' => '后',
        '風' => '风',
        '雲' => '云',
        '夢' => '梦',
        '聽' => '听',
        '聲' => '声',
        '樂' => '乐',
        '歌' => '歌',
        '與' => '与',
        '為' => '为',
        '國' => '国',
        '時' => '时',
        '間' => '间',
        '記' => '记',
        '忘' => '忘',
        '現' => '现',
        '場' => '场',
        '會' => '会',
        '版' => '版',
        '專' => '专',
        '輯' => '辑',
        other => other,
    }
}

/// Infer recording version tag from title/artist/album metadata (before noise stripping).
pub fn detect_version_tag(title: &str, artist: &str, album: &str) -> VersionTag {
    let combined = normalize_text(&format!("{title} {artist} {album}"));
    if combined.contains("伴奏")
        || combined.contains("instrumental")
        || combined.contains("karaoke")
        || combined.contains("off vocal")
    {
        return VersionTag::Accompaniment;
    }
    if combined.contains("dj") {
        return VersionTag::Dj;
    }
    if combined.contains("remix") || combined.contains("混音") {
        return VersionTag::Remix;
    }
    if combined.contains("live") || combined.contains("现场") || combined.contains("演唱会") {
        return VersionTag::Live;
    }
    if combined.contains("翻唱") || combined.contains("cover") {
        return VersionTag::Cover;
    }
    VersionTag::Original
}

/// Check whether two durations can refer to the same recording (strict auto-pick threshold:
/// `max(3s, 3%)`, while rejecting pairing a full track with a short preview clip).
pub fn durations_compatible_strict(a_ms: u64, b_ms: u64) -> bool {
    let diff = a_ms.abs_diff(b_ms);
    let max_val = a_ms.max(b_ms);
    let min_val = a_ms.min(b_ms);
    if max_val >= 120_000 && min_val <= 60_000 {
        return false;
    }
    let threshold = 3_000u64.max(max_val.saturating_mul(3) / 100);
    diff <= threshold
}

/// Rank and deduplicate multi-platform search candidates for a parsed `SearchIntent`, preserving
/// requested version precedence (e.g. "司南 春三月" -> Original before DJ/Accompaniment;
/// "春三月 伴奏" -> Accompaniment first) and first-page platform diversity (Stage 4 M02 & M08.2).
pub fn rank_search_candidates(
    intent: &SearchIntent,
    candidates: Vec<TrackCandidate>,
    limit: usize,
) -> Vec<TrackCandidate> {
    // 1. Deduplicate identical `(platform, song_id)`.
    let mut seen = HashSet::new();
    let mut unique: Vec<TrackCandidate> = candidates
        .into_iter()
        .filter(|c| seen.insert((c.platform, c.song_id.clone())))
        .collect();

    // 2. Score each candidate deterministically.
    unique.sort_by(|a, b| {
        let sa = score_candidate(intent, a);
        let sb = score_candidate(intent, b);
        sb.cmp(&sa).then_with(|| a.track_id.cmp(&b.track_id))
    });

    // 3. Enforce first-page platform diversity (no single platform monopolizes top results when others exist).
    let mut selected = Vec::with_capacity(limit.min(unique.len()));
    let mut deferred = Vec::new();
    let mut per_platform: HashMap<MusicPlatform, usize> = HashMap::new();
    let per_platform_cap = (limit / 2).max(2);

    for item in unique {
        let cnt = per_platform.entry(item.platform).or_insert(0);
        if *cnt < per_platform_cap && selected.len() < limit {
            *cnt += 1;
            selected.push(item);
        } else {
            deferred.push(item);
        }
    }
    for item in deferred {
        if selected.len() >= limit {
            break;
        }
        selected.push(item);
    }
    selected
}

fn score_candidate(intent: &SearchIntent, c: &TrackCandidate) -> i32 {
    let mut score = 0i32;
    if c.version_tag == intent.requested_version {
        score += 200;
    } else if !intent.explicit_version_requested && c.version_tag == VersionTag::Original {
        score += 180;
    } else if intent.explicit_version_requested && c.version_tag != intent.requested_version {
        score -= 150;
    }

    let norm_title = normalize_text(&c.title);
    let norm_artist = normalize_text(&c.artist);
    for tok in &intent.tokens {
        if norm_title.contains(tok) {
            score += 40;
        }
        if norm_artist.contains(tok) {
            score += 50;
        }
    }
    if c.duration_ms.is_some() {
        score += 10;
    }
    if !c.album.is_empty() {
        score += 5;
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent::parse_search_intent;
    use crate::track::format_track_id;

    #[test]
    fn stage4_m02_sinan_chunsanyue_and_accompaniment_ranking() {
        let items = vec![
            TrackCandidate {
                track_id: format_track_id(MusicPlatform::Wy, "2"),
                platform: MusicPlatform::Wy,
                song_id: "2".into(),
                title: "春三月 (DJ版)".into(),
                artist: "司南".into(),
                album: "春三月".into(),
                duration_ms: Some(210_000),
                version_tag: VersionTag::Dj,
                is_original: false,
                qualities: vec!["320k".into()],
            },
            TrackCandidate {
                track_id: format_track_id(MusicPlatform::Wy, "3"),
                platform: MusicPlatform::Wy,
                song_id: "3".into(),
                title: "春三月 (伴奏)".into(),
                artist: "司南".into(),
                album: "春三月".into(),
                duration_ms: Some(220_000),
                version_tag: VersionTag::Accompaniment,
                is_original: false,
                qualities: vec!["flac".into()],
            },
            TrackCandidate {
                track_id: format_track_id(MusicPlatform::Wy, "1"),
                platform: MusicPlatform::Wy,
                song_id: "1".into(),
                title: "春三月".into(),
                artist: "司南".into(),
                album: "春三月".into(),
                duration_ms: Some(220_000),
                version_tag: VersionTag::Original,
                is_original: true,
                qualities: vec!["flac".into()],
            },
        ];

        let r1 = rank_search_candidates(&parse_search_intent("司南 春三月"), items.clone(), 10);
        assert_eq!(r1[0].song_id, "1");
        assert_eq!(r1[0].version_tag, VersionTag::Original);

        let r2 = rank_search_candidates(&parse_search_intent("春三月 伴奏"), items, 10);
        assert_eq!(r2[0].song_id, "3");
        assert_eq!(r2[0].version_tag, VersionTag::Accompaniment);
    }
}
