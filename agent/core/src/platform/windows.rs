//! Windows platform capabilities, stdin service-event parser (for Go/Rust Launcher), and paths.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherServiceEvent {
    pub kind: String,
    pub code: u32,
}

pub fn windows_caps_hash() -> &'static str {
    gh_protocol::WINDOWS_UPDATE_CAPS_HASH
}

pub fn windows_engine_name() -> &'static str {
    "winrt_mediaplayer"
}
