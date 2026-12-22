//! TTS configuration validation matching existing Go Edge-TTS settings.

use gh_protocol::TtsConfigSyncPayload;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TtsConfigError {
    #[error("unsupported tts provider `{0}`")]
    InvalidProvider(String),
    #[error("volume_pct must be between 0 and 100")]
    InvalidVolume,
    #[error("invalid music_policy `{0}`")]
    InvalidMusicPolicy(String),
    #[error("invalid marquee_mode `{0}`")]
    InvalidMarqueeMode(String),
}

pub fn validate_tts_config(cfg: &TtsConfigSyncPayload) -> Result<(), TtsConfigError> {
    match cfg.provider.as_str() {
        "edge_tts" | "server_proxy" | "openai_compatible" => {}
        other => return Err(TtsConfigError::InvalidProvider(other.to_owned())),
    }
    if !(0..=100).contains(&cfg.volume_pct) {
        return Err(TtsConfigError::InvalidVolume);
    }
    match cfg.music_policy.as_str() {
        "pause" | "duck" | "keep" => {}
        other => return Err(TtsConfigError::InvalidMusicPolicy(other.to_owned())),
    }
    match cfg.marquee_mode.as_str() {
        "flash_then_banner" | "full" | "banner_only" | "silent" => {}
        other => return Err(TtsConfigError::InvalidMarqueeMode(other.to_owned())),
    }
    Ok(())
}

pub fn default_tts_config() -> TtsConfigSyncPayload {
    let mut cfg = TtsConfigSyncPayload {
        config_sha256: String::new(),
        provider: "edge_tts".into(),
        voice: "zh-CN-YunxiNeural".into(),
        rate: "+0%".into(),
        pitch: "+0Hz".into(),
        volume_pct: 90,
        music_policy: "pause".into(),
        marquee_mode: "flash_then_banner".into(),
        edge_endpoint:
            "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1".into(),
        edge_client_token: "6A5AA1D4EAFF4E9FB37E23D68491D6F4".into(),
        edge_chromium_ver: "143.0.3650.75".into(),
        edge_sec_gec_ver: "2-143.0.3650.75".into(),
        proxy_url: String::new(),
    };
    cfg.config_sha256 = cfg.compute_hash();
    cfg
}

pub fn validate_config(cfg: &TtsConfigSyncPayload) -> Result<(), String> {
    validate_tts_config(cfg).map_err(|e| e.to_string())?;
    let signed = |s: &str, suffix: &str, max: u16| {
        s.strip_suffix(suffix)
            .and_then(|v| v.strip_prefix(['+', '-']))
            .is_some_and(|v| {
                v.len() <= 3
                    && (suffix != "%" || v.len() <= 2 || v == "100")
                    && v.bytes().all(|b| b.is_ascii_digit())
                    && v.parse::<u16>().is_ok_and(|n| n <= max)
            })
    };
    if !(3..=80).contains(&cfg.voice.len())
        || !cfg.voice.as_bytes()[0].is_ascii_alphanumeric()
        || !cfg
            .voice
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !signed(&cfg.rate, "%", 100)
        || !signed(&cfg.pitch, "Hz", 999)
    {
        return Err("语音名称、语速或音调格式不正确。".into());
    }
    let endpoint = url::Url::parse(&cfg.edge_endpoint).map_err(|_| "语音服务地址无效。")?;
    let scheme_ok = match cfg.provider.as_str() {
        "edge_tts" => endpoint.scheme() == "wss",
        "server_proxy" => matches!(endpoint.scheme(), "http" | "https" | "wss"),
        _ => matches!(endpoint.scheme(), "http" | "https"),
    };
    if !scheme_ok
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.fragment().is_some()
    {
        return Err("语音服务地址与提供商不匹配。".into());
    }
    if endpoint.scheme() == "wss" {
        let version = |s: &str| {
            s.split('.').count() == 4
                && s.split('.')
                    .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        };
        if cfg.edge_client_token.is_empty()
            || cfg.edge_client_token.len() > 4096
            || !version(&cfg.edge_chromium_ver)
            || !cfg
                .edge_sec_gec_ver
                .split_once('-')
                .is_some_and(|(v, n)| matches!(v, "1" | "2") && version(n))
        {
            return Err("Edge 语音协议配置无效。".into());
        }
    }
    if !cfg.proxy_url.is_empty()
        && !url::Url::parse(&cfg.proxy_url)
            .is_ok_and(|p| matches!(p.scheme(), "http" | "https") && p.host_str().is_some())
    {
        return Err("语音代理地址无效。".into());
    }
    Ok(())
}
