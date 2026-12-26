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

/// Parse real audio duration in milliseconds from container/frame headers (FLAC STREAMINFO,
/// WAV fmt+data, MP3 Xing/Info/CBR frame header, fast-start M4A `mvhd` atom).
/// Returns `None` for unrecognized or synthetic headers so callers fall back to metadata duration.
pub fn parse_audio_duration_ms(header: &[u8], total_bytes: u64) -> Option<u64> {
    match detect_audio_format(header) {
        AudioFormat::Flac => parse_flac_duration_ms(header),
        AudioFormat::Wav => parse_wav_duration_ms(header),
        AudioFormat::Mp3 => parse_mp3_duration_ms(header, total_bytes),
        AudioFormat::M4a => parse_m4a_duration_ms(header),
        _ => None,
    }
}

fn parse_flac_duration_ms(header: &[u8]) -> Option<u64> {
    // 4-byte "fLaC" + 4-byte metadata block header + 34-byte STREAMINFO = 42 bytes
    if header.len() < 42 || &header[0..4] != b"fLaC" {
        return None;
    }
    let block_type = header[4] & 0x7f;
    let block_len = ((header[5] as usize) << 16) | ((header[6] as usize) << 8) | (header[7] as usize);
    if block_type != 0 || block_len != 34 {
        return None;
    }
    // STREAMINFO starts at offset 8:
    // bytes 10..18 inside STREAMINFO (offset 18..26): 20-bit sample_rate, 3-bit channels-1, 5-bit bps-1, 36-bit total_samples
    let sample_rate = ((header[18] as u64) << 12)
        | ((header[19] as u64) << 4)
        | ((header[20] as u64) >> 4);
    let total_samples = (((header[21] & 0x0f) as u64) << 32)
        | ((header[22] as u64) << 24)
        | ((header[23] as u64) << 16)
        | ((header[24] as u64) << 8)
        | (header[25] as u64);
    if !(8_000..=655_350).contains(&sample_rate) || total_samples == 0 {
        return None;
    }
    let ms = total_samples.saturating_mul(1_000) / sample_rate;
    (1..=86_400_000).contains(&ms).then_some(ms)
}

fn parse_wav_duration_ms(header: &[u8]) -> Option<u64> {
    if header.len() < 44 || &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    let mut byte_rate = 0u64;
    let mut data_size = 0u64;
    while pos + 8 <= header.len() {
        let id = &header[pos..pos + 4];
        let size = u32::from_le_bytes([
            header[pos + 4],
            header[pos + 5],
            header[pos + 6],
            header[pos + 7],
        ]) as u64;
        let payload = pos + 8;
        if id == b"fmt " && payload + 12 <= header.len() {
            byte_rate = u32::from_le_bytes([
                header[payload + 8],
                header[payload + 9],
                header[payload + 10],
                header[payload + 11],
            ]) as u64;
        } else if id == b"data" {
            data_size = size;
            break;
        }
        let step = (size as usize).saturating_add((size as usize) & 1);
        pos = payload.checked_add(step)?;
    }
    if byte_rate == 0 || data_size == 0 {
        return None;
    }
    let ms = data_size.saturating_mul(1_000) / byte_rate;
    (1..=86_400_000).contains(&ms).then_some(ms)
}

fn parse_mp3_duration_ms(header: &[u8], total_bytes: u64) -> Option<u64> {
    let mut offset = 0usize;
    if header.len() >= 10 && &header[0..3] == b"ID3" {
        let flags = header[5];
        let tag_size = (((header[6] & 0x7f) as usize) << 21)
            | (((header[7] & 0x7f) as usize) << 14)
            | (((header[8] & 0x7f) as usize) << 7)
            | ((header[9] & 0x7f) as usize);
        let footer = if (flags & 0x10) != 0 { 10 } else { 0 };
        offset = 10usize.saturating_add(tag_size).saturating_add(footer);
        if offset + 4 > header.len() {
            return None;
        }
    }
    let search_end = header.len().saturating_sub(4).min(offset.saturating_add(4096));
    let mut frame_pos = None;
    let mut i = offset;
    while i <= search_end {
        if header[i] == 0xff && (header[i + 1] & 0xe0) == 0xe0 {
            let ver = (header[i + 1] >> 3) & 0x03;
            let layer = (header[i + 1] >> 1) & 0x03;
            let br_idx = (header[i + 2] >> 4) & 0x0f;
            let sr_idx = (header[i + 2] >> 2) & 0x03;
            if ver != 1 && layer == 1 && br_idx != 0 && br_idx != 15 && sr_idx != 3 {
                frame_pos = Some((i, ver, br_idx as usize, sr_idx as usize, (header[i + 3] >> 6) & 0x03));
                break;
            }
        }
        i += 1;
    }
    let (pos, ver, br_idx, sr_idx, channel_mode) = frame_pos?;
    const BITRATES_V1_L3: [u32; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    const BITRATES_V2_L3: [u32; 16] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];
    const SR_V1: [u64; 3] = [44_100, 48_000, 32_000];
    const SR_V2: [u64; 3] = [22_050, 24_000, 16_000];
    const SR_V25: [u64; 3] = [11_025, 12_000, 8_000];

    let is_v1 = ver == 3;
    let bitrate_kbps = if is_v1 { BITRATES_V1_L3[br_idx] } else { BITRATES_V2_L3[br_idx] } as u64;
    let sample_rate = match ver {
        3 => SR_V1[sr_idx],
        2 => SR_V2[sr_idx],
        0 => SR_V25[sr_idx],
        _ => return None,
    };
    let samples_per_frame = if is_v1 { 1152u64 } else { 576u64 };
    let side_info = match (is_v1, channel_mode == 3) {
        (true, true) => 17usize,
        (true, false) => 32usize,
        (false, true) => 9usize,
        (false, false) => 17usize,
    };
    let xing_pos = pos + 4 + side_info;
    if xing_pos + 12 <= header.len()
        && (&header[xing_pos..xing_pos + 4] == b"Xing" || &header[xing_pos..xing_pos + 4] == b"Info")
    {
        let flags = u32::from_be_bytes([
            header[xing_pos + 4],
            header[xing_pos + 5],
            header[xing_pos + 6],
            header[xing_pos + 7],
        ]);
        if (flags & 0x01) != 0 {
            let frames = u32::from_be_bytes([
                header[xing_pos + 8],
                header[xing_pos + 9],
                header[xing_pos + 10],
                header[xing_pos + 11],
            ]) as u64;
            if frames > 0 {
                let ms = frames.saturating_mul(samples_per_frame).saturating_mul(1_000) / sample_rate;
                return (1..=86_400_000).contains(&ms).then_some(ms);
            }
        }
    }
    let audio_bytes = total_bytes.checked_sub(pos as u64)?;
    if bitrate_kbps == 0 || audio_bytes == 0 {
        return None;
    }
    let ms = audio_bytes.saturating_mul(8) / bitrate_kbps;
    (1..=86_400_000).contains(&ms).then_some(ms)
}

fn parse_m4a_duration_ms(header: &[u8]) -> Option<u64> {
    if header.len() < 16 || &header[4..8] != b"ftyp" {
        return None;
    }
    let mut pos = 0usize;
    while pos + 8 <= header.len() {
        let size32 = u32::from_be_bytes([header[pos], header[pos + 1], header[pos + 2], header[pos + 3]]) as usize;
        let box_type = &header[pos + 4..pos + 8];
        let (hdr_len, box_size) = if size32 == 1 && pos + 16 <= header.len() {
            let ext = u64::from_be_bytes([
                header[pos + 8],
                header[pos + 9],
                header[pos + 10],
                header[pos + 11],
                header[pos + 12],
                header[pos + 13],
                header[pos + 14],
                header[pos + 15],
            ]) as usize;
            (16, ext)
        } else {
            (8, size32)
        };
        if box_size < hdr_len {
            break;
        }
        if box_type == b"moov" {
            let end = header.len().min(pos.saturating_add(box_size));
            let mut inner = pos + hdr_len;
            while inner + 8 <= end {
                let isize = u32::from_be_bytes([
                    header[inner],
                    header[inner + 1],
                    header[inner + 2],
                    header[inner + 3],
                ]) as usize;
                let itype = &header[inner + 4..inner + 8];
                if isize < 8 {
                    break;
                }
                if itype == b"mvhd" && inner + 28 <= end {
                    let version = header[inner + 8];
                    let (timescale, dur) = if version == 0 {
                        let ts = u32::from_be_bytes([
                            header[inner + 20],
                            header[inner + 21],
                            header[inner + 22],
                            header[inner + 23],
                        ]) as u64;
                        let d = u32::from_be_bytes([
                            header[inner + 24],
                            header[inner + 25],
                            header[inner + 26],
                            header[inner + 27],
                        ]) as u64;
                        (ts, d)
                    } else if version == 1 && inner + 40 <= end {
                        let ts = u32::from_be_bytes([
                            header[inner + 28],
                            header[inner + 29],
                            header[inner + 30],
                            header[inner + 31],
                        ]) as u64;
                        let d = u64::from_be_bytes([
                            header[inner + 32],
                            header[inner + 33],
                            header[inner + 34],
                            header[inner + 35],
                            header[inner + 36],
                            header[inner + 37],
                            header[inner + 38],
                            header[inner + 39],
                        ]);
                        (ts, d)
                    } else {
                        return None;
                    };
                    if timescale > 0 && dur > 0 {
                        let ms = dur.saturating_mul(1_000) / timescale;
                        return (1..=86_400_000).contains(&ms).then_some(ms);
                    }
                    return None;
                }
                inner = inner.saturating_add(isize);
            }
            return None;
        }
        pos = pos.saturating_add(box_size);
    }
    None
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

    let parsed_duration = actual_duration_ms.or_else(|| parse_audio_duration_ms(header, size_bytes));

    // Check preview truncation against expected long-track duration (never penalize genuinely short songs).
    if let (Some(exp), Some(act)) = (expected_duration_ms, parsed_duration) {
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

    let ref_duration = parsed_duration
        .filter(|n| *n > 0)
        .or(expected_duration_ms.filter(|n| *n > 0));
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

    #[test]
    fn parses_real_flac_wav_m4a_header_durations_and_rejects_short_preview_even_with_large_cover() {
        // Real FLAC STREAMINFO: 44100 Hz, 30s (1_323_000 samples) -> preview for a 240s track
        // even if padded with a huge 10 MiB embedded cover image.
        let sample_rate: u64 = 44_100;
        let samples_30s: u64 = 44_100 * 30;
        let mut flac_30s = vec![0u8; 42];
        flac_30s[0..4].copy_from_slice(b"fLaC");
        flac_30s[4] = 0x80; // last block, type 0 (STREAMINFO)
        flac_30s[5..8].copy_from_slice(&[0x00, 0x00, 34]); // length 34
        flac_30s[18] = ((sample_rate >> 12) & 0xff) as u8;
        flac_30s[19] = ((sample_rate >> 4) & 0xff) as u8;
        flac_30s[20] = (((sample_rate & 0x0f) << 4) as u8) | 0x02; // 2ch
        flac_30s[21] = (0x70) | (((samples_30s >> 32) & 0x0f) as u8);
        flac_30s[22] = ((samples_30s >> 24) & 0xff) as u8;
        flac_30s[23] = ((samples_30s >> 16) & 0xff) as u8;
        flac_30s[24] = ((samples_30s >> 8) & 0xff) as u8;
        flac_30s[25] = (samples_30s & 0xff) as u8;

        assert_eq!(parse_audio_duration_ms(&flac_30s, 10_000_000), Some(30_000));
        let preview = verify_audio_integrity(
            &flac_30s,
            10_000_000,
            Some(240_000),
            None,
            QualityTier::Flac,
        );
        assert!(!preview.valid);
        assert_eq!(preview.quality_evidence, QualityEvidence::SuspectedPreview);

        // Minimal WAV header: 176400 byte_rate (44.1kHz 16-bit stereo), 10s data = 1_764_000 bytes
        let mut wav = vec![0u8; 44];
        wav[0..4].copy_from_slice(b"RIFF");
        wav[8..12].copy_from_slice(b"WAVE");
        wav[12..16].copy_from_slice(b"fmt ");
        wav[16..20].copy_from_slice(&16u32.to_le_bytes());
        wav[28..32].copy_from_slice(&176_400u32.to_le_bytes());
        wav[36..40].copy_from_slice(b"data");
        wav[40..44].copy_from_slice(&1_764_000u32.to_le_bytes());
        assert_eq!(parse_audio_duration_ms(&wav, 1_764_044), Some(10_000));

        // Minimal fast-start M4A header: ftyp(16) + moov(36) containing mvhd v0 (timescale=1000, dur=215000)
        let mut m4a = vec![0u8; 52];
        m4a[0..4].copy_from_slice(&16u32.to_be_bytes());
        m4a[4..8].copy_from_slice(b"ftyp");
        m4a[16..20].copy_from_slice(&36u32.to_be_bytes());
        m4a[20..24].copy_from_slice(b"moov");
        m4a[24..28].copy_from_slice(&28u32.to_be_bytes());
        m4a[28..32].copy_from_slice(b"mvhd");
        m4a[32] = 0; // version 0
        m4a[44..48].copy_from_slice(&1000u32.to_be_bytes());
        m4a[48..52].copy_from_slice(&215_000u32.to_be_bytes());
        assert_eq!(parse_audio_duration_ms(&m4a, 5_000_000), Some(215_000));
    }
}
