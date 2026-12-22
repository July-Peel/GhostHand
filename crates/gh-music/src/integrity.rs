//! Magic-byte container detection, bitrate/size thresholds, fake-FLAC/corrupt-tail checks,
//! and explicit `QualityEvidence` reporting (Stage 4 M04).

use serde::{Deserialize, Serialize};

use crate::quality::QualityTier;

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

impl AudioFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Ogg => "ogg",
            Self::Wav => "wav",
            Self::Aac => "aac",
            Self::Unknown => "bin",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Flac => "audio/flac",
            Self::Mp3 => "audio/mpeg",
            Self::M4a => "audio/mp4",
            Self::Ogg => "audio/ogg",
            Self::Wav => "audio/wav",
            Self::Aac => "audio/aac",
            Self::Unknown => "application/octet-stream",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityEvidence {
    VerifiedLossless,
    VerifiedLossy,
    SuspectedPreview,
    FakeLossless,
    CorruptPayload,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioIntegrityVerdict {
    pub valid: bool,
    pub format: AudioFormat,
    pub bitrate_kbps: Option<u32>,
    pub actual_quality: Option<String>,
    pub quality_evidence: QualityEvidence,
    pub reason: Option<String>,
}

/// Detect audio container purely from leading file header bytes (never trusting URL suffix or MIME).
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
    Some(((bytes as u128 * 8) / (duration_ms as u128)).min(u32::MAX as u128) as u32)
}

/// Evaluate audio payload integrity combining magic bytes, expected duration, received byte count,
/// requested quality, and optional actual decoded duration (Stage 4 M04).
pub fn verify_audio_integrity(
    header: &[u8],
    size_bytes: u64,
    expected_duration_ms: Option<u64>,
    actual_duration_ms: Option<u64>,
    requested_quality: QualityTier,
) -> AudioIntegrityVerdict {
    if size_bytes < 1024 || looks_like_text_error_body(header) {
        return AudioIntegrityVerdict {
            valid: false,
            format: AudioFormat::Unknown,
            bitrate_kbps: None,
            actual_quality: None,
            quality_evidence: QualityEvidence::CorruptPayload,
            reason: Some("body is empty, truncated, or an HTML/JSON error page".into()),
        };
    }

    let format = detect_audio_format(header);
    if format == AudioFormat::Unknown {
        return AudioIntegrityVerdict {
            valid: false,
            format,
            bitrate_kbps: None,
            actual_quality: None,
            quality_evidence: QualityEvidence::CorruptPayload,
            reason: Some("unrecognized audio container magic header".into()),
        };
    }

    // Check preview truncation against expected long-track duration (never penalize genuinely short songs).
    if let (Some(exp), Some(act)) = (expected_duration_ms, actual_duration_ms) {
        if exp >= 120_000 && act <= 65_000 {
            return AudioIntegrityVerdict {
                valid: false,
                format,
                bitrate_kbps: estimate_bitrate_kbps(size_bytes, act),
                actual_quality: None,
                quality_evidence: QualityEvidence::SuspectedPreview,
                reason: Some(format!(
                    "decoded duration {act}ms is a preview clip for expected {exp}ms track"
                )),
            };
        }
    }

    let ref_duration=actual_duration_ms.filter(|n|*n>0).or(expected_duration_ms.filter(|n|*n>0));
    let bitrate_kbps=ref_duration.and_then(|ms|estimate_bitrate_kbps(size_bytes,ms));
    let lossless=matches!(format,AudioFormat::Flac|AudioFormat::Wav);
    // Keep these thresholds in sync with Go ValidateAudioSize. Very short
    // recordings and missing durations need byte floors instead of a rate.
    let (standard,high,short_floor)=match format {
        AudioFormat::Flac|AudioFormat::Wav=>(350,0,256 << 10),
        AudioFormat::Mp3=>(80,160,128 << 10),
        _=>(60,150,128 << 10),
    };
    let trial=match ref_duration{
        Some(ms) if ms>=45_000=>bitrate_kbps.unwrap_or_default()<standard,
        Some(_)=>size_bytes<short_floor,
        None=>size_bytes<1 << 20,
    };
    if trial || (lossless && ref_duration.is_none() && size_bytes<4 << 20){
        return AudioIntegrityVerdict{
            valid:false,format,bitrate_kbps,actual_quality:None,
            quality_evidence:if trial{QualityEvidence::SuspectedPreview}else{QualityEvidence::FakeLossless},
            reason:Some(if trial{"trial or incomplete audio clip"}else{"insufficient data to verify lossless audio"}.into()),
        };
    }
    let (actual_quality,evidence)=if lossless {
        let q=if requested_quality.is_lossless_or_above(){requested_quality}else{QualityTier::Flac};
        (Some(q.as_str().to_owned()),QualityEvidence::VerifiedLossless)
    }else{
        let high_quality=bitrate_kbps.map_or(size_bytes>=2 << 20,|kbps|kbps>=high);
        let q=if !high_quality {QualityTier::K128}
            else if bitrate_kbps.is_some_and(|kbps|kbps>=300) || (bitrate_kbps.is_none() && requested_quality==QualityTier::K320) {QualityTier::K320}
            else if bitrate_kbps.is_none() && requested_quality==QualityTier::K128 {QualityTier::K128}
            else {QualityTier::K192};
        (Some(q.as_str().to_owned()),QualityEvidence::VerifiedLossy)
    };

    AudioIntegrityVerdict {
        valid: true,
        format,
        bitrate_kbps,
        actual_quality,
        quality_evidence: evidence,
        reason: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_magic_headers_rejects_html_and_flags_6kbps_preview() {
        assert_eq!(detect_audio_format(b"fLaC\x00\x00\x00\x22"), AudioFormat::Flac);
        assert_eq!(detect_audio_format(b"ID3\x04\x00\x00"), AudioFormat::Mp3);
        assert!(looks_like_text_error_body(b"  <html>403 Forbidden</html>"));
        assert_eq!(estimate_bitrate_kbps(192_000, 240_000), Some(6));

        let v = verify_audio_integrity(
            b"ID3\x04\x00\x00\x00\x00",
            192_000,
            Some(240_000),
            None,
            QualityTier::K128,
        );
        assert!(!v.valid);
        assert_eq!(v.quality_evidence, QualityEvidence::SuspectedPreview);

        let flac_ok = verify_audio_integrity(
            b"fLaC\x00\x00\x00\x22",
            28_000_000,
            Some(240_000),
            Some(240_000),
            QualityTier::Flac,
        );
        assert!(flac_ok.valid);
        assert_eq!(flac_ok.quality_evidence, QualityEvidence::VerifiedLossless);
    }
}
