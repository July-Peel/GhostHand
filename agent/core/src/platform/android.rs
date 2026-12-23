//! Android platform capabilities and Media3/Root module boundaries (Stage 4 C02).

pub fn android_caps_hash() -> &'static str {
    gh_protocol::ANDROID_UPDATE_CAPS_HASH
}

pub fn android_engine_name() -> &'static str {
    "media3_exoplayer"
}

/// Keep the existing APK status file in sync with the authenticated controller session.
pub(crate) fn write_status(online: bool) {
    if crate::identity::current_platform() != gh_protocol::Platform::Android {
        return;
    }
    let path = std::path::Path::new("/data/adb/ghosthand/run/status.json");
    let tmp = path.with_extension("json.new");
    let mut status = serde_json::json!({"online":online, "version":crate::config::CORE_VERSION});
    if let Some((percent, charging)) = crate::tasks::session::battery() {
        status["battery_pct"] = percent.into();
        status["charging"] = charging.into();
    }
    if let Err(error) =
        std::fs::write(&tmp, status.to_string()).and_then(|_| std::fs::rename(tmp, path))
    {
        tracing::warn!(%error, "could not publish Android Core status");
    }
}
