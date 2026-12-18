//! Linux platform capabilities and headless/systemd boundaries (Stage 4 C02).

pub fn linux_caps_hash() -> &'static str {
    gh_protocol::LINUX_UPDATE_CAPS_HASH
}

pub fn linux_supports_audio_playback() -> bool {
    // Stage 4 §0: never extrapolate Windows/Android audio playback onto Linux/SSH automatically.
    false
}
