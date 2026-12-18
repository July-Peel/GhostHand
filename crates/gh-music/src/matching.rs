//! Track title/artist normalization, version tag detection, and duration tolerance rules.

use unicode_normalization::UnicodeNormalization;

use crate::track::VersionTag;

/// Legacy duration match tolerance (15 seconds).
pub const LEGACY_DURATION_TOLERANCE_MS: u64 = 15_000;

/// Normalize text with NFKC (fullwidth -> halfwidth) and lowercase trimming.
pub fn normalize_text(input: &str) -> String {
    input
        .nfkc()
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Infer recording version tag from title/artist/album metadata.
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
    let threshold = 3_000u64.max((max_val * 3) / 100);
    diff <= threshold
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_detection_separates_original_dj_and_accompaniment() {
        assert_eq!(detect_version_tag("春三月", "司南", "春三月"), VersionTag::Original);
        assert_eq!(detect_version_tag("春三月 (DJ版)", "司南", ""), VersionTag::Dj);
        assert_eq!(detect_version_tag("春三月 伴奏", "司南", ""), VersionTag::Accompaniment);
        assert_eq!(detect_version_tag("春三月 (Live)", "司南", ""), VersionTag::Live);
    }

    #[test]
    fn preview_clip_never_matches_full_track() {
        assert!(!durations_compatible_strict(240_000, 30_000));
        assert!(durations_compatible_strict(240_000, 245_000));
    }
}
