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
