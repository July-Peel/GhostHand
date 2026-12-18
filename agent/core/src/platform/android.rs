//! Android platform capabilities and Media3/Root module boundaries (Stage 4 C02).

pub fn android_caps_hash() -> &'static str {
    gh_protocol::ANDROID_UPDATE_CAPS_HASH
}

pub fn android_engine_name() -> &'static str {
    "media3_exoplayer"
}
