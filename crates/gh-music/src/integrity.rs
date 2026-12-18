//! Magic-byte container detection and bitrate/integrity checks (Stage 4 M04).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    Flac,
    Mp3,
    M4a,
    Ogg,
    Wav,
    Aac,
    Unknown,
}

/// Detect audio container purely from leading file header bytes (never trusting URL suffix).
pub fn detect_audio_format(header: &[u8]) -> AudioFormat {
    if header.len() >= 4 && &header[0..4] == b"fLaC" {
        return AudioFormat::Flac;
    }
    if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WAVE" {
        return AudioFormat::Wav;
    }
    if header.len() >= 4 && &header[0..4] == b"OggS" {
        return AudioFormat::Ogg;
    }
    if header.len() >= 12 && &header[4..8] == b"ftyp" {
        return AudioFormat::M4a;
    }
    if header.len() >= 3 && &header[0..3] == b"ID3" {
        return AudioFormat::Mp3;
    }
    if header.len() >= 2 && header[0] == 0xff {
        let b1 = header[1];
        if (b1 & 0xf6) == 0xf0 {
            return AudioFormat::Aac;
        }
        if (b1 & 0xe0) == 0xe0 {
            return AudioFormat::Mp3;
        }
    }
    AudioFormat::Unknown
}

/// Reject HTML/JSON error pages masquerading as audio bodies.
pub fn looks_like_text_error_body(header: &[u8]) -> bool {
    let trimmed = header
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .take(16)
        .collect::<Vec<_>>();
    trimmed.starts_with(b"<") || trimmed.starts_with(b"{") || trimmed.starts_with(b"[")
}

/// Estimate average bitrate: `kbps = bytes * 8 / duration_ms` (Stage 4 M04).
pub fn estimate_bitrate_kbps(bytes: u64, duration_ms: u64) -> Option<u32> {
    if duration_ms == 0 {
        return None;
    }
    Some(((bytes as u128 * 8) / (duration_ms as u128)) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_magic_headers_and_rejects_html_error() {
        assert_eq!(detect_audio_format(b"fLaC\x00\x00\x00\x22"), AudioFormat::Flac);
        assert_eq!(detect_audio_format(b"ID3\x04\x00\x00"), AudioFormat::Mp3);
        assert!(looks_like_text_error_body(b"  <html>403 Forbidden</html>"));
        assert_eq!(estimate_bitrate_kbps(192_000, 240_000), Some(6));
    }
}
