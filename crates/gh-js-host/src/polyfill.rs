//! Restricted `lx.utils` / Buffer encoding polyfills provided to sandboxed LX music scripts
//! without exposing host filesystem, process, or OS interfaces (Stage 4 M01).

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use sha2::{Digest, Sha256};

/// Decode a Buffer-compatible string (`utf8`, `hex`, `base64`, `base64url`) into bytes.
pub fn buffer_from(input: &str, encoding: &str) -> Result<Vec<u8>, String> {
    match encoding.to_ascii_lowercase().as_str() {
        "utf8" | "utf-8" | "" => Ok(input.as_bytes().to_vec()),
        "hex" => hex::decode(input.trim()).map_err(|e| e.to_string()),
        "base64" => STANDARD.decode(input.trim()).map_err(|e| e.to_string()),
        "base64url" => URL_SAFE_NO_PAD
            .decode(input.trim())
            .map_err(|e| e.to_string()),
        other => Err(format!("unsupported buffer encoding `{other}`")),
    }
}

/// Encode bytes to a Buffer-compatible string (`utf8`, `hex`, `base64`, `base64url`).
pub fn buffer_to_string(bytes: &[u8], encoding: &str) -> Result<String, String> {
    match encoding.to_ascii_lowercase().as_str() {
        "utf8" | "utf-8" | "" => Ok(String::from_utf8_lossy(bytes).into_owned()),
        "hex" => Ok(hex::encode(bytes)),
        "base64" => Ok(STANDARD.encode(bytes)),
        "base64url" => Ok(URL_SAFE_NO_PAD.encode(bytes)),
        other => Err(format!("unsupported buffer encoding `{other}`")),
    }
}

pub fn sha256_hex_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}
