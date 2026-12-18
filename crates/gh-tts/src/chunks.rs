//! Sentence-aware text chunking for TTS synthesis pipelines.

/// Split text into chunks of at most `max_chars` Unicode scalar values, preferring sentence
/// boundaries (`。`, `！`, `？`, `\n`, `.`, `!`, `?`).
pub fn split_tts_chunks(input: &str, max_chars: usize) -> Vec<String> {
    let limit = max_chars.max(1);
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for ch in trimmed.chars() {
        current.push(ch);
        current_len += 1;
        let is_break = matches!(ch, '。' | '！' | '？' | '\n' | '.' | '!' | '?');
        if current_len >= limit || (is_break && current_len >= limit / 2) {
            let piece = current.trim();
            if !piece.is_empty() {
                chunks.push(piece.to_owned());
            }
            current.clear();
            current_len = 0;
        }
    }
    let rest = current.trim();
    if !rest.is_empty() {
        chunks.push(rest.to_owned());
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
