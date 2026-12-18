//! Browser extension status reporting boundary (Windows desktop only).

use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub struct BrowserExtensionStatus {
    pub connected: bool,
    pub active_tabs: usize,
}
