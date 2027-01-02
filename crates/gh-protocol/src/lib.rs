//! GhostHand 2.0 protocol crate.
//!
//! Preserves byte-level wire compatibility with the Go v1 (`proto/`) implementation
//! while introducing negotiated 2.0 probe extensions (`tcping_v1` and optional host metrics).

pub mod desktop;
pub mod ipc;
pub mod music;
pub mod probe;
pub mod sms;
pub mod ssh;
pub mod ssh_mcp;
pub mod terminal;
pub mod tool_manifest;
pub mod tool_manifest_models;
pub mod tool_validate;
pub mod tools;
pub mod update;
pub mod wire;

pub use desktop::*;
pub use ipc::*;
pub use music::*;
pub use probe::*;
pub use sms::*;
pub use ssh::*;
pub use terminal::*;
pub use tool_manifest::*;
pub use tool_manifest_models::*;
pub use tool_validate::*;
pub use tools::*;
pub use update::*;
pub use wire::*;

/// Escape `<`, `>`, `&`, `\u2028`, and `\u2029` to match Go's `encoding/json.Marshal` output.
///
/// Go's `encoding/json` escapes HTML-sensitive characters (`<`, `>`, `&`) as `\u003c`, `\u003e`,
/// `\u0026` as well as line/paragraph separators `\u2028` and `\u2029`. Using this helper after
/// `serde_json::to_vec` guarantees byte-identical signed/hashed payloads between Go and Rust.
pub(crate) fn to_go_compat_json<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, serde_json::Error> {
    let raw = serde_json::to_string(value)?;
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    Ok(out.into_bytes())
}

/// Deserialize JSON `null` or missing value as `T::default()`.
///
/// Go's `encoding/json` marshals nil slices and nil maps as JSON `null`. Applying this
/// helper ensures Rust deserializes Go-emitted payloads seamlessly.
pub(crate) fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

/// Compute lowercase hex-encoded SHA-256 digest matching `proto.SHA256`.
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// Hash an on-disk executable without allocating a buffer the size of the file.
pub fn file_sha256_hex(path: &std::path::Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let expected = file.metadata()?.len();
    if expected == 0 || std::io::copy(&mut file, &mut hash)? != expected {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(hex::encode(hash.finalize()))
}
