//! Sentence-aware text chunking for TTS synthesis pipelines.

/// Split text into chunks of at most `max_chars` Unicode scalar values, preferring sentence
/// boundaries (`。`, `！`, `？`, `\n`, `.`, `!`, `?`).
pub fn split_tts_chunks(input: &str, max_chars: usize) -> Vec<String> {
    let limit = max_chars.max(1);
    let normalized = input.replace("\r\n", "\n");
    let chars: Vec<_> = normalized.chars().collect();
    let mut remaining = chars.as_slice();
    let mut chunks = Vec::new();
    while !remaining.is_empty() {
        let mut stop = remaining.len().min(limit);
        if remaining.len() > limit {
            // Go scans backwards from rune 299 down to 150. A short final
            // segment is never split just because it contains punctuation.
            if let Some(last) = (limit / 2..limit).rev().find(|&idx| {
                matches!(
                    remaining[idx],
                    '。' | '！' | '？' | '；' | '.' | '!' | '?' | ';' | '\n'
                )
            }) {
                stop = last + 1;
            }
        }
        let piece: String = remaining[..stop].iter().collect();
        if !piece.trim().is_empty() {
            chunks.push(piece.trim().to_owned());
        }
        remaining = &remaining[stop..];
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_long_text_respecting_bounds() {
        let chunks = split_tts_chunks("第一句话。第二句话！第三句话？", 6);
        assert_eq!(chunks.len(), 3);
        assert!(chunks.iter().all(|c| c.chars().count() <= 6));
    }
}
