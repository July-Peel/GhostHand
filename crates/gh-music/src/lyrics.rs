//! LRC lyric parser and formatter producing `AudioSubtitle` segments for native marquee/lyric display.

use gh_protocol::AudioSubtitle;

/// Parse standard `[mm:ss.xx]` / `[mm:ss.xxx]` LRC text into sorted `AudioSubtitle` lines.
pub fn parse_lrc(lrc: &str) -> Vec<AudioSubtitle> {
    let mut entries: Vec<(i64, String)> = Vec::new();
    let mut budget = 128 * 1024usize;
    for raw_line in lrc.trim_start_matches('\u{feff}').lines().take(4096) {
        let mut rest = raw_line.trim();
        let mut timestamps = Vec::new();
        while rest.starts_with('[') && timestamps.len() < 32 {
            let Some(end) = rest.find(']') else { break };
            let tag = &rest[1..end];
            if let Some(ms) = parse_lrc_timestamp(tag) {
                timestamps.push(ms);
            }
            rest = &rest[end + 1..];
        }
        let text = rest.trim().to_owned();
        if text.is_empty() || timestamps.is_empty() {
            continue;
        }
        for ts in timestamps {
            if text.len() > budget || entries.len() >= 4096 { break; }
            budget -= text.len();
            entries.push((ts, text.clone()));
        }
    }
    entries.sort_by_key(|(ts, _)| *ts);

    let mut out = Vec::with_capacity(entries.len());
    for (idx, (start_ms, text)) in entries.iter().enumerate() {
        let end_ms = entries
            .get(idx + 1)
            .map(|(next_ts, _)| (*next_ts).max(*start_ms + 500))
            .unwrap_or(*start_ms + 5_000);
        out.push(AudioSubtitle {
            start_ms: *start_ms,
            end_ms,
            text: text.clone(),
        });
    }
    out
}

fn parse_lrc_timestamp(tag: &str) -> Option<i64> {
    let (min_s, sec_part) = tag.split_once(':')?;
    let mins: i64 = min_s.parse().ok()?;
    let (sec_s, frac_s) = sec_part.split_once('.').unwrap_or((sec_part, "0"));
    let secs: i64 = sec_s.parse().ok()?;
    if !(0..=9999).contains(&mins) || !(0..60).contains(&secs)
        || !frac_s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let ms: i64 = match frac_s.len() {
        0 => 0,
        1 => frac_s.parse::<i64>().ok()? * 100,
        2 => frac_s.parse::<i64>().ok()? * 10,
        _ => frac_s[..3].parse::<i64>().ok()?,
    };
    Some(mins * 60_000 + secs * 1_000 + ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc_lines_in_chronological_order() {
        let lrc = "[00:12.50]第一句\n[00:18.000]第二句\n";
        let subs = parse_lrc(lrc);
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].start_ms, 12_500);
        assert_eq!(subs[0].end_ms, 18_000);
        assert_eq!(subs[1].text, "第二句");
    }
}
