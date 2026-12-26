//! Track title/artist normalization, version tag detection, duration tolerance, and multi-platform
//! candidate ranking with first-page diversity (Stage 4 M02 & M08.2).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use unicode_normalization::UnicodeNormalization;

use crate::intent::SearchIntent;
use crate::track::{MusicPlatform, TrackCandidate, VersionTag};

const HAN_VARIANTS_RAW: &str = include_str!("han_variants.txt");

/// Legacy duration match tolerance (15 seconds).
pub const LEGACY_DURATION_TOLERANCE_MS: u64 = 15_000;

fn han_variants_map() -> &'static HashMap<char, char> {
    static MAP: OnceLock<HashMap<char, char>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map = HashMap::with_capacity(3000);
        for line in HAN_VARIANTS_RAW.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let mut chars = trimmed.chars();
            while let (Some(trad), Some(simp)) = (chars.next(), chars.next()) {
                map.insert(trad, simp);
            }
        }
        map
    })
}

/// Normalize text with NFKC (fullwidth -> halfwidth), full Unihan traditional->simplified folding,
/// and lowercase whitespace compaction.
pub fn normalize_text(input: &str) -> String {
    let map = han_variants_map();
    let folded: String = input
        .nfkc()
        .map(|c| *map.get(&c).unwrap_or(&c))
        .collect();
    folded
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_ascii_word(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

fn marker_at(text: &str, marker: &str, start: usize) -> bool {
    let bytes = text.as_bytes();
    let mbytes = marker.as_bytes();
    if mbytes.is_empty() {
        return false;
    }
    let end = start + mbytes.len();
    let left_ok = !is_ascii_word(mbytes[0]) || start == 0 || !is_ascii_word(bytes[start - 1]);
    let right_ok =
        !is_ascii_word(mbytes[mbytes.len() - 1]) || end == bytes.len() || !is_ascii_word(bytes[end]);
    left_ok && right_ok
}

fn has_version_marker(text: &str, markers: &[&str]) -> bool {
    for &marker in markers {
        let mut offset = 0;
        while let Some(pos) = text[offset..].find(marker) {
            let idx = offset + pos;
            if marker_at(text, marker, idx) {
                return true;
            }
            offset = idx + marker.len();
        }
    }
    false
}

fn is_artist_separator(c: char) -> bool {
    matches!(c, '、' | '/' | '&' | '＆' | ',' | '，' | ';' | '；')
}

/// Split collaborative artists and mixed-script stage names (e.g. "G.E.M.邓紫棋" / "周深/毛不易")
/// for resilient cross-platform artist matching (aligned with Go `version_filter.go`).
pub fn split_artists(raw: &str) -> Vec<String> {
    let replaced = raw
        .replace(['（', '(', '）', ')'], "/");
    let mut names = Vec::new();
    let mut push_unique = |name: String| {
        if !name.is_empty() && !names.iter().any(|existing| existing == &name) {
            names.push(name);
        }
    };
    for part in replaced.split(is_artist_separator) {
        let norm = normalize_text(part);
        if norm.is_empty() {
            continue;
        }
        push_unique(norm.clone());
        let mut han = String::new();
        let mut other = String::new();
        let mut other_letters = 0usize;
        for ch in norm.chars() {
            if ('\u{4e00}'..='\u{9fff}').contains(&ch) || ('\u{3400}'..='\u{4dbf}').contains(&ch) {
                han.push(ch);
            } else {
                other.push(ch);
                if ch.is_alphabetic() {
                    other_letters += 1;
                }
            }
        }
        if !han.is_empty() && !other.is_empty() {
            if han.chars().count() >= 2 {
                push_unique(han);
            }
            if other_letters >= 2 {
                let cleaned = other.trim().to_owned();
                if !cleaned.is_empty() {
                    push_unique(cleaned);
                }
            }
        }
    }
    names
}

/// Returns true if two artist strings share at least one normalized performer identity.
pub fn artists_compatible(a: &str, b: &str) -> bool {
    let left = split_artists(a);
    let right = split_artists(b);
    if left.is_empty() || right.is_empty() {
        return normalize_text(a) == normalize_text(b);
    }
    left.iter().any(|name| right.iter().any(|other| other == name))
}

/// Strip bracketed noise suffixes (e.g. `(Live)` / `【完整版】`) to obtain a comparable core title.
pub fn core_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut depth = 0usize;
    for ch in title.chars() {
        match ch {
            '(' | '（' | '[' | '【' => depth += 1,
            ')' | '）' | ']' | '】' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let stem = normalize_text(&out);
    if stem.is_empty() {
        normalize_text(title)
    } else {
        stem
    }
}

/// Infer recording version tag from title/artist/album metadata (before noise stripping),
/// using word-boundary ASCII matching and preserving performer DJ prefixes (Go `version_filter.go`).
pub fn detect_version_tag(title: &str, artist: &str, album: &str) -> VersionTag {
    const ACCOMPANIMENT: &[&str] = &[
        "伴奏",
        "消音",
        "纯音乐",
        "钢琴版",
        "吉他版",
        "古筝版",
        "笛子版",
        "八音盒",
        "翻奏",
        "ktv版",
        "ktv",
        "instrumental",
        "karaoke",
        "off vocal",
        "bgm",
    ];
    const DJ_MARKERS: &[&str] = &["dj版", "dj舞曲", "djheap", "dj"];
    const REMIX_MARKERS: &[&str] = &[
        "remix",
        "混音",
        "慢摇",
        "电音版",
        "电音",
        "加快",
        "加速版",
        "加速",
        "降调",
        "升调",
        "slowed",
        "speed up",
        "sped up",
        "0.8x",
        "0.9x",
        "1.1x",
        "1.2x",
        "3d环绕",
        "串烧",
        "合集",
        "高潮版",
        "剪辑版",
    ];
    const LIVE_MARKERS: &[&str] = &[
        "现场版",
        "现场",
        "演唱会",
        "音乐节",
        "国剧盛典",
        "盛典",
        "晚会",
        "巡演",
        "live",
        "unplugged",
        "acoustic",
    ];
    const COVER_MARKERS: &[&str] = &[
        "翻唱",
        "原唱",
        "翻自",
        "致敬",
        "女声版",
        "男声版",
        "烟嗓版",
        "弹唱",
        "模仿",
        "cover",
    ];

    // Strip leading performer "DJ " prefix (e.g. "DJ Snake") so an original track by a DJ artist
    // is not misclassified as a DJ remix; version markers in title/album still apply.
    let norm_artist_raw = normalize_text(artist);
    let cleaned_artist = norm_artist_raw
        .split(is_artist_separator)
        .map(|part| {
            let trimmed = part.trim();
            if let Some(rest) = trimmed.strip_prefix("dj") {
                if (rest.is_empty() || !is_ascii_word(rest.as_bytes()[0]))
                    && !trimmed.starts_with("dj版")
                    && !trimmed.starts_with("dj舞曲")
                {
                    return rest.trim();
                }
            }
            trimmed
        })
        .collect::<Vec<_>>()
        .join(" ");

    let meta_text = normalize_text(&format!("{title} {album}"));

    if has_version_marker(&meta_text, ACCOMPANIMENT)
        || has_version_marker(&cleaned_artist, ACCOMPANIMENT)
    {
        return VersionTag::Accompaniment;
    }
    if has_version_marker(&meta_text, DJ_MARKERS)
        || has_version_marker(&cleaned_artist, DJ_MARKERS)
    {
        return VersionTag::Dj;
    }
    if has_version_marker(&meta_text, REMIX_MARKERS)
        || has_version_marker(&cleaned_artist, REMIX_MARKERS)
    {
        return VersionTag::Remix;
    }
    if has_version_marker(&meta_text, LIVE_MARKERS)
        || has_version_marker(&cleaned_artist, LIVE_MARKERS)
    {
        return VersionTag::Live;
    }
    if has_version_marker(&meta_text, COVER_MARKERS)
        || has_version_marker(&cleaned_artist, COVER_MARKERS)
    {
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
                pic: String::new(),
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
                pic: String::new(),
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
                pic: String::new(),
            },
        ];

        let r1 = rank_search_candidates(&parse_search_intent("司南 春三月"), items.clone(), 10);
        assert_eq!(r1[0].song_id, "1");
        assert_eq!(r1[0].version_tag, VersionTag::Original);

        let r2 = rank_search_candidates(&parse_search_intent("春三月 伴奏"), items, 10);
        assert_eq!(r2[0].song_id, "3");
        assert_eq!(r2[0].version_tag, VersionTag::Accompaniment);
    }

    #[test]
    fn full_han_folding_word_boundaries_and_artist_splitting_work() {
        assert_eq!(normalize_text("龍的傳人 繁體測試"), "龙的传人 繁体测试");
        // Word boundaries prevent false positives on substrings containing "dj"/"live"/"cover".
        assert_eq!(
            detect_version_tag("Adjacent Discover", "DJ Snake", "Olive"),
            VersionTag::Original
        );
        assert_eq!(
            detect_version_tag("春三月 (DJ版)", "司南", ""),
            VersionTag::Dj
        );
        assert!(artists_compatible("周杰伦 / 费玉清", "周杰伦、费玉清"));
        assert!(artists_compatible("G.E.M.邓紫棋", "邓紫棋"));
        assert_eq!(core_title("晴天 (Live 版)"), "晴天");
    }
}
