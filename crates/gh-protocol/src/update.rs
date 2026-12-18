//! Release manifest signing and device maintenance operation wire types.
//! Mirrors `proto/connection.go` (`Release.SignedBytes`, `Operation`, `OperationOutcome`).

use serde::{Deserialize, Serialize};

use crate::to_go_compat_json;
use crate::wire::Platform;

pub const RELEASE_SIGN_DOMAIN_PREFIX: &[u8] = b"ghosthand-release-v1\n";

/// Field order MUST match `proto.Release` in `proto/connection.go` for exact `signed_bytes()` parity!
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "version")]
    pub version: String,
    #[serde(rename = "platform")]
    pub platform: Platform,
    #[serde(rename = "arch")]
    pub arch: String,
    #[serde(rename = "component")]
    pub component: String,
    #[serde(rename = "size")]
    pub size: i64,
    #[serde(rename = "sha256")]
    pub sha256: String,
    #[serde(rename = "signature")]
    pub signature: String,
}

impl Release {
    /// Returns the exact bytes signed by Ed25519 matching Go's `(Release).SignedBytes()`.
    ///
    /// Format: `"ghosthand-release-v1\n"` + Go-compatible JSON with `signature: ""`.
    pub fn signed_bytes(&self) -> Vec<u8> {
        let mut manifest = self.clone();
        manifest.signature.clear();
        let json_bytes = to_go_compat_json(&manifest).expect("Release always serializes");
        let mut out = Vec::with_capacity(RELEASE_SIGN_DOMAIN_PREFIX.len() + json_bytes.len());
        out.extend_from_slice(RELEASE_SIGN_DOMAIN_PREFIX);
        out.extend_from_slice(&json_bytes);
        out
    }
}

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "hours", default, skip_serializing_if = "is_zero_i32")]
    pub hours: i32,
    #[serde(rename = "release", default, skip_serializing_if = "Option::is_none")]
    pub release: Option<Release>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationOutcome {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "success")]
    pub success: bool,
    #[serde(rename = "detail")]
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogTicket {
    #[serde(rename = "token")]
    pub token: String,
    #[serde(rename = "expires_at")]
    pub expires_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_signed_bytes_match_go_format_and_html_escaping() {
        let rel = Release {
            id: "rel_01".into(),
            version: "2.0.0-rc<1>&dev".into(),
            platform: Platform::Windows,
            arch: "amd64".into(),
            component: "core-binary".into(),
            size: 1024,
            sha256: "abcdef".into(),
            signature: "existing-sig-ignored".into(),
        };
        let signed = String::from_utf8(rel.signed_bytes()).unwrap();
        assert_eq!(
            signed,
            "ghosthand-release-v1\n{\"id\":\"rel_01\",\"version\":\"2.0.0-rc\\u003c1\\u003e\\u0026dev\",\"platform\":\"windows\",\"arch\":\"amd64\",\"component\":\"core-binary\",\"size\":1024,\"sha256\":\"abcdef\",\"signature\":\"\"}"
        );
    }
}
