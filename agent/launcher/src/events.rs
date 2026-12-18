//! JSON-line `ServiceEvent` protocol written over Core child stdin, byte-compatible with Go
//! `frontend/launcher/state/state.go` (`ServiceEvent { Kind, Code }`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceEvent {
    pub kind: String,
    pub code: u32,
}

impl ServiceEvent {
    pub fn session_change(code: u32) -> Self {
        Self {
            kind: "session".into(),
            code,
        }
    }

    pub fn power_change(code: u32) -> Self {
        Self {
            kind: "power".into(),
            code,
        }
    }

    pub fn encode_json_line(&self) -> Result<String, serde_json::Error> {
        let mut s = serde_json::to_string(self)?;
        s.push('\n');
        Ok(s)
    }
}
