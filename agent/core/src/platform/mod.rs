//! Platform capability profiles for Windows, Linux, and Android.

pub mod android;
pub mod linux;
pub mod windows;

use gh_protocol::Platform;

pub fn platform_caps_hash(platform: &Platform) -> &'static str {
    match platform {
        Platform::Windows => windows::windows_caps_hash(),
        Platform::Linux => linux::linux_caps_hash(),
        Platform::Android => android::android_caps_hash(),
        Platform::Unknown => "m4-tasks-v1-unknown",
    }
}

pub fn platform_supports_audio(platform: &Platform) -> bool {
    matches!(platform, Platform::Windows | Platform::Android)
}
