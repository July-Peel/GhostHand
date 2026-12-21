//! Restricted `lx.utils` / Buffer encoding polyfills provided to sandboxed LX music scripts
//! without exposing host filesystem, process, or OS interfaces (Stage 4 M01).

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use sha2::{Digest, Sha256};

/// Decode a Buffer-compatible string (`utf8`, `hex`, `base64`, `base64url`) into bytes.
pub fn buffer_from(input: &str, encoding: &str) -> Result<Vec<u8>, String> {
    match encoding.to_ascii_lowercase().as_str() {
        "utf8" | "utf-8" | "" => Ok(input.as_bytes().to_vec()),
        "utf16le" | "utf-16le" | "ucs2" | "ucs-2" => Ok(input
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect()),
        "hex" => hex::decode(input.trim()).map_err(|e| e.to_string()),
        "base64" => STANDARD.decode(input.trim()).map_err(|e| e.to_string()),
        "base64url" => {
            let value = input.trim();
            URL_SAFE_NO_PAD
                .decode(value)
                .or_else(|_| URL_SAFE.decode(value))
                .or_else(|_| STANDARD_NO_PAD.decode(value))
                .map_err(|e| e.to_string())
        }
        "latin1" | "binary" | "ascii" => Ok(input.bytes().collect()),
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
        "base64url_padded" | "base64url-padded" => Ok(URL_SAFE.encode(bytes)),
        "latin1" | "binary" => Ok(bytes.iter().map(|b| *b as char).collect()),
        "ascii" => Ok(bytes
            .iter()
            .map(|b| if b.is_ascii() { *b as char } else { '?' })
            .collect()),
        "utf16le" | "utf-16le" | "ucs2" | "ucs-2" => {
            let units = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect::<Vec<_>>();
            Ok(String::from_utf16_lossy(&units))
        }
        other => Err(format!("unsupported buffer encoding `{other}`")),
    }
}

pub fn sha256_hex_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

/// 受限 zlib 压缩辅助函数（对应 `lx.utils.zlib.deflate`，单次上限 2 MiB）。
pub fn zlib_deflate(input: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Write;
    const MAX_BUF: usize = 2 << 20;
    if input.len() > MAX_BUF {
        return Err("zlib deflate input exceeds 2 MiB limit".into());
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(input).map_err(|e| e.to_string())?;
    encoder.finish().map_err(|e| e.to_string())
}

/// 受限 zlib 解压辅助函数（对应 `lx.utils.zlib.inflate`，严格限制解压输出上限 2 MiB 防炸弹）。
pub fn zlib_inflate(input: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    const MAX_BUF: usize = 2 << 20;
    let decoder = flate2::read::ZlibDecoder::new(input);
    let mut out = Vec::new();
    decoder
        .take((MAX_BUF + 1) as u64)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() > MAX_BUF {
        return Err("zlib inflate output exceeds 2 MiB limit".into());
    }
    Ok(out)
}
