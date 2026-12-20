//! Edge-TTS SSML builder and Sec-MS-GEC token generator matching Go Edge-TTS protocol hot-config.

use gh_protocol::{sha256_hex, TtsConfigSyncPayload};

/// Windows FILETIME epoch offset between 1601-01-01 and 1970-01-01 in seconds.
const WIN_EPOCH_SECS: u64 = 11_644_473_600;

/// Compute Edge-TTS `Sec-MS-GEC` digest from Unix epoch seconds and hot-configured client token.
pub fn compute_sec_ms_gec(unix_secs: u64, client_token: &str) -> String {
    speech_signature(unix_secs, client_token, "1-")
}

pub fn speech_signature(unix_secs: u64, client_token: &str, version: &str) -> String {
    let mut ticks = unix_secs.saturating_add(WIN_EPOCH_SECS);
    ticks -= ticks % 300;
    let filetime = (ticks as u128) * 10_000_000;
    let material = format!("{filetime}{client_token}");
    if version.starts_with("2-") {
        super::gec::signature(material.as_bytes())
    } else {
        sha256_hex(material.as_bytes()).to_ascii_uppercase()
    }
}

/// Escape XML entities for SSML body safety.
pub fn escape_ssml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Build an Edge-TTS SSML document using the active `TtsConfigSyncPayload` voice/rate/pitch.
pub fn build_ssml(cfg: &TtsConfigSyncPayload, text: &str) -> String {
    let escaped = escape_ssml_text(text);
    let mut parts = cfg.voice.split('-');
    let locale = match (parts.next(), parts.next()) {
        (Some(lang), Some(region)) => escape_ssml_text(&format!("{lang}-{region}")),
        _ => "en-US".to_owned(),
    };
    format!(
        "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='{locale}'>\
         <voice name='{}'><prosody pitch='{}' rate='{}' volume='+0%'>{}</prosody></voice></speak>",
        escape_ssml_text(&cfg.voice),
        escape_ssml_text(&cfg.pitch),
        escape_ssml_text(&cfg.rate),
        escaped
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sec_ms_gec_is_64_uppercase_hex_and_ssml_escapes_xml() {
        let token = compute_sec_ms_gec(1_800_000_000, "6A5AA1D4EAFF4E9FB37E23D68491D6F4");
        assert_eq!(token.len(), 64);
        assert!(token
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));

        let cfg = TtsConfigSyncPayload {
            config_sha256: String::new(),
            provider: "edge_tts".into(),
            voice: "zh-CN-XiaoxiaoNeural".into(),
            rate: "+0%".into(),
            pitch: "+0Hz".into(),
            volume_pct: 85,
            music_policy: "duck".into(),
            marquee_mode: "flash_then_banner".into(),
            edge_endpoint: String::new(),
            edge_client_token: String::new(),
            edge_chromium_ver: String::new(),
            edge_sec_gec_ver: String::new(),
            proxy_url: String::new(),
        };
        let ssml = build_ssml(&cfg, "A < B & C");
        assert!(ssml.contains("A &lt; B &amp; C"));
    }
}
