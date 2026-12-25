//! Restricted `lx.utils` / Buffer / Crypto / Zlib / URL polyfills provided to sandboxed LX music
//! scripts without exposing host filesystem, process, or OS interfaces (Stage 4 M01).

use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

/// 单次脚本二进制缓冲区或请求体/响应体的硬上限（2 MiB）。
pub const MAX_SANDBOX_BUFFER_BYTES: usize = 2 << 20;

/// Decode a Buffer-compatible string (`utf8`, `hex`, `base64`, `base64url`, `latin1`, `utf16le`) into bytes.
pub fn buffer_from(input: &str, encoding: &str) -> Result<Vec<u8>, String> {
    if input.len() > MAX_SANDBOX_BUFFER_BYTES * 2 {
        return Err("input exceeds buffer limit".into());
    }
    let out = match encoding.trim().to_ascii_lowercase().as_str() {
        "utf8" | "utf-8" | "" => input.as_bytes().to_vec(),
        "utf16le" | "utf-16le" | "ucs2" | "ucs-2" => input
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect(),
        "hex" => {
            let clean: String = input.chars().filter(|c| !c.is_whitespace()).collect();
            hex::decode(&clean).map_err(|e| e.to_string())?
        }
        "base64" | "base64url" => {
            let mut normalized = String::with_capacity(input.len());
            for ch in input.chars() {
                match ch {
                    ' ' | '\t' | '\r' | '\n' => continue,
                    '-' => normalized.push('+'),
                    '_' => normalized.push('/'),
                    other => normalized.push(other),
                }
            }
            let trimmed = normalized.trim_end_matches('=');
            STANDARD_NO_PAD
                .decode(trimmed)
                .or_else(|_| STANDARD.decode(&normalized))
                .or_else(|_| URL_SAFE_NO_PAD.decode(input.trim().trim_end_matches('=')))
                .or_else(|_| URL_SAFE.decode(input.trim()))
                .map_err(|e| e.to_string())?
        }
        "latin1" | "binary" | "ascii" => input.chars().map(|c| (c as u32 & 0xff) as u8).collect(),
        other => return Err(format!("unsupported buffer encoding `{other}`")),
    };
    if out.len() > MAX_SANDBOX_BUFFER_BYTES {
        return Err("decoded buffer exceeds 2 MiB limit".into());
    }
    Ok(out)
}

/// Encode bytes to a Buffer-compatible string (`utf8`, `hex`, `base64`, `base64url`, `latin1`, `utf16le`).
pub fn buffer_to_string(bytes: &[u8], encoding: &str) -> Result<String, String> {
    match encoding.trim().to_ascii_lowercase().as_str() {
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

/// 纯 Rust RFC 1321 MD5 摘要实现（专供 `lx.utils.crypto.md5` 签名计算，无额外依赖）。
pub fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (idx, word) in chunk.chunks_exact(4).enumerate() {
            m[idx] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    hex::encode(digest)
}

/// 纯 Rust AES 加密实现（对应 `lx.utils.crypto.aesEncrypt`，兼容 `cbc`/`ecb`/`ctr`/`cfb`/`ofb` 与 AES-128/192/256）。
pub fn aes_encrypt(
    data: &[u8],
    mode: &str,
    key: &[u8],
    iv: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    if data.len() > MAX_SANDBOX_BUFFER_BYTES {
        return Err("AES input exceeds 2 MiB limit".into());
    }
    let mode_lower = mode.trim().to_ascii_lowercase();
    let is_ecb = mode_lower.ends_with("ecb");
    let iv_bytes: [u8; 16] = if is_ecb {
        [0u8; 16]
    } else {
        match iv {
            None => [0u8; 16],
            Some(slice) if slice.len() == 16 => {
                let mut arr = [0u8; 16];
                arr.copy_from_slice(slice);
                arr
            }
            Some(_) => return Err("invalid AES IV length (expected 16 bytes)".into()),
        }
    };

    enum AesCipher {
        K128(Aes128),
        K192(Aes192),
        K256(Aes256),
    }
    impl AesCipher {
        fn encrypt(&self, block: &mut [u8; 16]) {
            let mut ga = GenericArray::from(*block);
            match self {
                Self::K128(c) => c.encrypt_block(&mut ga),
                Self::K192(c) => c.encrypt_block(&mut ga),
                Self::K256(c) => c.encrypt_block(&mut ga),
            }
            block.copy_from_slice(&ga);
        }
    }

    let cipher = match key.len() {
        16 => AesCipher::K128(
            Aes128::new_from_slice(key).map_err(|_| "invalid AES-128 key".to_owned())?,
        ),
        24 => AesCipher::K192(
            Aes192::new_from_slice(key).map_err(|_| "invalid AES-192 key".to_owned())?,
        ),
        32 => AesCipher::K256(
            Aes256::new_from_slice(key).map_err(|_| "invalid AES-256 key".to_owned())?,
        ),
        other => return Err(format!("invalid AES key length `{other}` (expected 16/24/32)")),
    };

    if mode_lower.ends_with("ctr") {
        let mut out = vec![0u8; data.len()];
        let mut counter = u128::from_be_bytes(iv_bytes);
        for (chunk_in, chunk_out) in data.chunks(16).zip(out.chunks_mut(16)) {
            let mut ks = counter.to_be_bytes();
            cipher.encrypt(&mut ks);
            for (o, (&i, &k)) in chunk_out.iter_mut().zip(chunk_in.iter().zip(ks.iter())) {
                *o = i ^ k;
            }
            counter = counter.wrapping_add(1);
        }
        return Ok(out);
    }

    if mode_lower.ends_with("cfb") {
        let mut out = vec![0u8; data.len()];
        let mut state = iv_bytes;
        for (chunk_in, chunk_out) in data.chunks(16).zip(out.chunks_mut(16)) {
            let mut ks = state;
            cipher.encrypt(&mut ks);
            for idx in 0..chunk_in.len() {
                chunk_out[idx] = chunk_in[idx] ^ ks[idx];
            }
            if chunk_in.len() == 16 {
                state.copy_from_slice(chunk_out);
            }
        }
        return Ok(out);
    }

    if mode_lower.ends_with("ofb") {
        let mut out = vec![0u8; data.len()];
        let mut state = iv_bytes;
        for (chunk_in, chunk_out) in data.chunks(16).zip(out.chunks_mut(16)) {
            cipher.encrypt(&mut state);
            for (o, (&i, &k)) in chunk_out.iter_mut().zip(chunk_in.iter().zip(state.iter())) {
                *o = i ^ k;
            }
        }
        return Ok(out);
    }

    if mode_lower.ends_with("cbc") || is_ecb {
        let pad = 16 - (data.len() % 16);
        let mut out = Vec::with_capacity(data.len() + pad);
        out.extend_from_slice(data);
        out.resize(data.len() + pad, pad as u8);
        if mode_lower.ends_with("cbc") {
            let mut prev = iv_bytes;
            for chunk in out.chunks_exact_mut(16) {
                let mut block = [0u8; 16];
                for i in 0..16 {
                    block[i] = chunk[i] ^ prev[i];
                }
                cipher.encrypt(&mut block);
                chunk.copy_from_slice(&block);
                prev = block;
            }
        } else {
            for chunk in out.chunks_exact_mut(16) {
                let mut block = [0u8; 16];
                block.copy_from_slice(chunk);
                cipher.encrypt(&mut block);
                chunk.copy_from_slice(&block);
            }
        }
        return Ok(out);
    }

    Err(format!("unsupported AES mode `{mode}`"))
}

/// 受限 zlib 压缩辅助函数（对应 `lx.utils.zlib.deflate`，单次上限 2 MiB）。
pub fn zlib_deflate(input: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Write;
    if input.len() > MAX_SANDBOX_BUFFER_BYTES {
        return Err("zlib deflate input exceeds 2 MiB limit".into());
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(input).map_err(|e| e.to_string())?;
    let out = encoder.finish().map_err(|e| e.to_string())?;
    if out.len() > MAX_SANDBOX_BUFFER_BYTES {
        return Err("zlib deflate output exceeds 2 MiB limit".into());
    }
    Ok(out)
}

/// 受限 zlib/gzip 解压辅助函数（对应 `lx.utils.zlib.inflate`，自动兼容 gzip 头并严格限制解压输出上限 2 MiB 防炸弹）。
pub fn zlib_inflate(input: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    if input.len() > MAX_SANDBOX_BUFFER_BYTES {
        return Err("zlib inflate input exceeds 2 MiB limit".into());
    }
    let mut out = Vec::new();
    if input.starts_with(&[0x1f, 0x8b]) {
        let decoder = flate2::read::GzDecoder::new(input);
        decoder
            .take((MAX_SANDBOX_BUFFER_BYTES + 1) as u64)
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())?;
    } else {
        let decoder = flate2::read::ZlibDecoder::new(input);
        decoder
            .take((MAX_SANDBOX_BUFFER_BYTES + 1) as u64)
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())?;
    }
    if out.len() > MAX_SANDBOX_BUFFER_BYTES {
        return Err("zlib inflate output exceeds 2 MiB limit".into());
    }
    Ok(out)
}

/// 解析 URL 结构体字段（对齐 Go 1.0 `polyfill.go` 的 `parseURL`）。
pub fn parse_url_parts(raw: &str, base: &str) -> Result<serde_json::Value, String> {
    let parsed = if base.is_empty() {
        Url::parse(raw).map_err(|e| format!("Invalid URL: {e}"))?
    } else {
        let base_url = Url::parse(base).map_err(|e| format!("Invalid base URL: {e}"))?;
        base_url
            .join(raw)
            .map_err(|e| format!("Invalid URL: {e}"))?
    };
    let protocol = format!("{}:", parsed.scheme());
    let hostname = parsed.host_str().unwrap_or_default().to_owned();
    let port = parsed.port().map(|p| p.to_string()).unwrap_or_default();
    let host = if port.is_empty() {
        hostname.clone()
    } else {
        format!("{hostname}:{port}")
    };
    let origin = if host.is_empty() {
        "null".to_owned()
    } else {
        format!("{}://{host}", parsed.scheme())
    };
    let pathname = if parsed.path().is_empty() && !host.is_empty() {
        "/".to_owned()
    } else {
        parsed.path().to_owned()
    };
    let search = match parsed.query() {
        Some(q) if !q.is_empty() => format!("?{q}"),
        _ => String::new(),
    };
    let hash = match parsed.fragment() {
        Some(f) if !f.is_empty() => format!("#{f}"),
        _ => String::new(),
    };
    Ok(json!({
        "href": parsed.as_str(),
        "origin": origin,
        "protocol": protocol,
        "host": host,
        "hostname": hostname,
        "port": port,
        "pathname": pathname,
        "search": search,
        "hash": hash,
        "username": parsed.username(),
        "password": parsed.password().unwrap_or_default(),
    }))
}

/// 解析 URL 查询串为有序键值数组（兼容 `URLSearchParams`）。
pub fn parse_query_params(text: &str) -> Vec<(String, String)> {
    let trimmed = text.strip_prefix('?').unwrap_or(text);
    if trimmed.is_empty() {
        return Vec::new();
    }
    url::form_urlencoded::parse(trimmed.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// 按 `application/x-www-form-urlencoded` 规则转义单个查询参数键或值。
pub fn escape_query_param(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

/// 注入到 Boa 沙箱的完整 LX Music 2.0 兼容层脚本（移植自 Go 1.0 `proto/musicsource/polyfill.go`）。
///
/// 返回一个私有宿主跳板对象，不向 `globalThis` 暴露任何内部 `__gh_*` 函数，同时让所有 JS 闭包
/// （请求处理器、HTTP 回调、定时器回调）完全由 Boa GC 托管，杜绝跨界悬挂指针。
pub const LX_POLYFILL_JS: &str = r#"
(() => {
  const hostLog = globalThis.__gh_log;
  const hostParseURL = globalThis.__gh_parseURL;
  const hostParams = globalThis.__gh_params;
  const hostEscapeParam = globalThis.__gh_escapeParam;
  const hostDecode = globalThis.__gh_decode;
  const hostEncode = globalThis.__gh_encode;
  const hostScheduleTimer = globalThis.__gh_timeout;
  const hostClearTimer = globalThis.__gh_clearTimeout;
  const hostEnqueueHttp = globalThis.__gh_httpRequest;
  const hostCancelHttp = globalThis.__gh_cancelHttp;
  const hostSetHasHandler = globalThis.__gh_setHasHandler;
  const hostSendEvent = globalThis.__gh_sendEvent;
  const hostAes = globalThis.__gh_aes;
  const hostRsa = globalThis.__gh_rsa;
  const hostMd5 = globalThis.__gh_md5;
  const hostSha256 = globalThis.__gh_sha256;
  const hostRandom = globalThis.__gh_random;
  const hostZlib = globalThis.__gh_zlib;

  for (const internalKey of [
    '__gh_log', '__gh_parseURL', '__gh_params', '__gh_escapeParam',
    '__gh_decode', '__gh_encode', '__gh_timeout', '__gh_clearTimeout',
    '__gh_httpRequest', '__gh_cancelHttp', '__gh_setHasHandler', '__gh_sendEvent',
    '__gh_aes', '__gh_rsa', '__gh_md5', '__gh_sha256', '__gh_random', '__gh_zlib',
  ]) {
    delete globalThis[internalKey];
  }

  const MAX_BUF = 2097152;
  const RawArrayBuffer = globalThis.ArrayBuffer;
  const RawUint8Array = globalThis.Uint8Array;
  for (const name of [
    'ArrayBuffer', 'Uint8Array', 'Uint8ClampedArray', 'Int8Array',
    'Uint16Array', 'Int16Array', 'Uint32Array', 'Int32Array',
    'Float32Array', 'Float64Array', 'BigInt64Array', 'BigUint64Array',
  ]) {
    const ctor = globalThis[name];
    if (!ctor) continue;
    const limit = MAX_BUF / (ctor.BYTES_PER_ELEMENT || 1);
    globalThis[name] = new Proxy(ctor, {
      construct(target, args, receiver) {
        if (
          (typeof args[0] === 'number' && args[0] > limit) ||
          (args[0] && typeof args[0] === 'object' && args[0].length > limit)
        ) {
          throw new RangeError('Buffer too large');
        }
        return Reflect.construct(target, args, receiver);
      },
    });
  }

  globalThis.window = globalThis;
  globalThis.self = globalThis;
  globalThis.global = globalThis;

  let requestHandler = null;
  const httpCallbacks = new Map();
  const timerCallbacks = new Map();

  globalThis.queueMicrotask = fn => {
    if (typeof fn !== 'function') throw new TypeError('queueMicrotask requires a function');
    Promise.resolve().then(fn);
  };

  globalThis.setTimeout = (fn, delay = 0, ...args) => {
    if (typeof fn !== 'function') throw new TypeError('timer requires a function');
    const id = hostScheduleTimer(Number(delay) || 0, false);
    if (id > 0) timerCallbacks.set(id, { fn, args });
    return id;
  };

  globalThis.setInterval = (fn, delay = 0, ...args) => {
    if (typeof fn !== 'function') throw new TypeError('timer requires a function');
    const id = hostScheduleTimer(Number(delay) || 0, true);
    if (id > 0) timerCallbacks.set(id, { fn, args });
    return id;
  };

  globalThis.clearTimeout = globalThis.clearInterval = id => {
    const numId = Number(id) || 0;
    timerCallbacks.delete(numId);
    hostClearTimer(numId);
  };

  const consoleText = value => {
    if (typeof value === 'string') return value;
    try {
      const s = JSON.stringify(value);
      return s === undefined ? String(value) : s;
    } catch (_) {
      return '[unprintable value]';
    }
  };
  const log = (level, args) => hostLog(level + ': ' + args.map(consoleText).join(' '));
  const consoleAPI = {};
  for (const level of ['log', 'info', 'warn', 'error', 'debug', 'group', 'groupCollapsed', 'table', 'dir', 'trace']) {
    consoleAPI[level] = (...args) => log(level, args);
  }
  for (const method of ['groupEnd', 'time', 'timeEnd', 'timeLog', 'count', 'countReset', 'clear']) {
    consoleAPI[method] = () => {};
  }
  consoleAPI.assert = (condition, ...args) => {
    if (!condition) log('assert', args.length ? args : ['Assertion failed']);
  };
  globalThis.console = consoleAPI;

  function Buffer(value, encoding) {
    if (typeof value === 'string') value = hostDecode(value, encoding || 'utf8');
    if (value && value.type === 'Buffer' && Array.isArray(value.data)) value = value.data;
    if (typeof value === 'number' && value > MAX_BUF) throw new RangeError('Buffer too large');
    if (value && typeof value === 'object' && value.length > MAX_BUF) throw new RangeError('Buffer too large');
    const buf = new RawUint8Array(value);
    Object.setPrototypeOf(buf, Buffer.prototype);
    return buf;
  }
  Object.setPrototypeOf(Buffer.prototype, RawUint8Array.prototype);
  Object.setPrototypeOf(Buffer, RawUint8Array);
  Buffer.prototype.toString = function(encoding, start, end) {
    return hostEncode(this.subarray(start || 0, end === undefined ? this.length : end), encoding || 'utf8');
  };
  Buffer.from = function(value, encoding) {
    if (typeof value === 'string') value = hostDecode(value, encoding || 'utf8');
    if (value && value.type === 'Buffer' && Array.isArray(value.data)) value = value.data;
    if (value instanceof RawArrayBuffer) return Buffer(value);
    if (value && value.length > MAX_BUF) throw new RangeError('Buffer too large');
    return Buffer(value);
  };
  Buffer.alloc = function(length, fill, encoding) {
    const n = Number(length) || 0;
    if (n < 0 || n > MAX_BUF) throw new RangeError('Buffer too large');
    const buf = Buffer(n);
    if (fill !== undefined) {
      if (typeof fill === 'string') {
        const pattern = Buffer.from(fill, encoding || 'utf8');
        if (pattern.length > 0) {
          for (let i = 0; i < n; i++) buf[i] = pattern[i % pattern.length];
        }
      } else {
        buf.fill(Number(fill) & 0xff);
      }
    }
    return buf;
  };
  Buffer.allocUnsafe = function(length) { return Buffer.alloc(length); };
  Buffer.concat = function(values, length) {
    if (!Array.isArray(values)) throw new TypeError('list must be an array');
    if (length === undefined) length = values.reduce((n, v) => n + v.length, 0);
    if (length > MAX_BUF) throw new RangeError('Buffer too large');
    const result = Buffer.alloc(length);
    let offset = 0;
    for (const value of values) {
      const view = value instanceof RawUint8Array ? value : Buffer.from(value);
      const take = Math.min(view.length, length - offset);
      if (take > 0) result.set(view.subarray(0, take), offset);
      offset += take;
      if (offset >= length) break;
    }
    return result;
  };
  Buffer.byteLength = function(value, encoding) {
    if (typeof value === 'string') return hostDecode(value, encoding || 'utf8').length;
    if (value && typeof value.byteLength === 'number') return value.byteLength;
    return value && typeof value.length === 'number' ? value.length : 0;
  };
  Buffer.isBuffer = function(value) { return value instanceof Buffer; };
  globalThis.Buffer = Buffer;

  globalThis.atob = s => hostEncode(hostDecode(String(s), 'base64'), 'latin1');
  globalThis.btoa = s => hostEncode(hostDecode(String(s), 'latin1'), 'base64');

  function TextEncoder() {}
  TextEncoder.prototype.encode = function(s) {
    return hostDecode(String(s === undefined ? '' : s), 'utf8');
  };
  function TextDecoder(label) {
    this.encoding = label ? String(label).toLowerCase() : 'utf-8';
  }
  TextDecoder.prototype.decode = function(b) {
    return hostEncode(b === undefined ? new RawUint8Array() : b, this.encoding || 'utf8');
  };
  globalThis.TextEncoder = TextEncoder;
  globalThis.TextDecoder = TextDecoder;

  function URLSearchParams(init) {
    if (init === undefined) init = '';
    this.items = typeof init === 'string'
      ? Array.from(hostParams(init), pair => [String(pair[0]), String(pair[1])])
      : init && typeof init[Symbol.iterator] === 'function'
        ? Array.from(init, pair => Array.from(pair, String))
        : Object.entries(init || {}).map(([k, v]) => [k, String(v)]);
  }
  URLSearchParams.prototype.append = function(k, v) {
    this.items.push([String(k), String(v)]);
    this._changed?.();
  };
  URLSearchParams.prototype.set = function(k, v) {
    k = String(k);
    v = String(v);
    const i = this.items.findIndex(p => p[0] === k);
    if (i < 0) this.items.push([k, v]);
    else {
      this.items[i][1] = v;
      this.items = this.items.filter((p, j) => p[0] !== k || j === i);
    }
    this._changed?.();
  };
  URLSearchParams.prototype.delete = function(k) {
    this.items = this.items.filter(p => p[0] !== String(k));
    this._changed?.();
  };
  URLSearchParams.prototype.get = function(k) {
    const found = this.items.find(p => p[0] === String(k));
    return found ? found[1] : null;
  };
  URLSearchParams.prototype.getAll = function(k) {
    return this.items.filter(p => p[0] === String(k)).map(p => p[1]);
  };
  URLSearchParams.prototype.has = function(k) { return this.get(k) !== null; };
  URLSearchParams.prototype.sort = function() {
    this.items.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
    this._changed?.();
  };
  URLSearchParams.prototype.entries = function() { return this.items[Symbol.iterator](); };
  URLSearchParams.prototype.keys = function() { return this.items.map(p => p[0])[Symbol.iterator](); };
  URLSearchParams.prototype.values = function() { return this.items.map(p => p[1])[Symbol.iterator](); };
  URLSearchParams.prototype[Symbol.iterator] = function() { return this.entries(); };
  URLSearchParams.prototype.forEach = function(f, selfArg) {
    for (const [k, v] of this.items) f.call(selfArg, v, k, this);
  };
  URLSearchParams.prototype.toString = function() {
    return this.items.map(([k, v]) => hostEscapeParam(k) + '=' + hostEscapeParam(v)).join('&');
  };
  globalThis.URLSearchParams = URLSearchParams;

  function URL(input, base) {
    Object.assign(this, hostParseURL(String(input), String(base === undefined ? '' : base)));
    this.searchParams = new URLSearchParams(this.search);
    this.searchParams._changed = () => {
      const query = this.searchParams.toString();
      this.search = query ? '?' + query : '';
      this.href = this.href.split(/[?#]/)[0] + this.search + this.hash;
    };
  }
  URL.prototype.toString = function() { return this.href; };
  URL.prototype.toJSON = function() { return this.href; };
  globalThis.URL = URL;

  const lx = globalThis.lx;
  lx.on = (event, fn) => {
    if (typeof fn !== 'function') throw new TypeError('invalid lx.on handler');
    const name = String(event);
    if (name === 'request') {
      requestHandler = fn;
      hostSetHasHandler(true);
    } else {
      hostLog('lx.on: ignored unsupported event ' + name);
    }
    return Promise.resolve();
  };

  lx.send = (event, data) => {
    hostSendEvent(String(event), data);
    return Promise.resolve();
  };

  lx.request = (url, options, cb) => {
    let opts = options;
    let callback = cb;
    if (typeof options === 'function') {
      callback = options;
      opts = {};
    }
    if (typeof callback !== 'function') {
      throw new TypeError('request callback required');
    }
    if (!opts || typeof opts !== 'object') opts = {};
    const bodyRaw = opts.body;
    let binaryBody = null;
    if (bodyRaw && ArrayBuffer.isView(bodyRaw)) {
      binaryBody = new RawUint8Array(bodyRaw.buffer, bodyRaw.byteOffset, bodyRaw.byteLength);
    } else if (bodyRaw instanceof RawArrayBuffer) {
      binaryBody = new RawUint8Array(bodyRaw);
    }
    const id = hostEnqueueHttp(String(url), opts, binaryBody);
    httpCallbacks.set(id, callback);
    return () => {
      httpCallbacks.delete(id);
      hostCancelHttp(id);
    };
  };

  lx.utils = {
    buffer: {
      from: Buffer.from.bind(Buffer),
      bufToString: (value, encoding = 'utf8') => hostEncode(value, encoding),
    },
    crypto: {
      aesEncrypt: (data, mode, key, iv) => Buffer.from(hostAes(data, mode, key, iv)),
      rsaEncrypt: (data, key, padding) => Buffer.from(hostRsa(data, key, padding)),
      randomBytes: n => Buffer.from(hostRandom(n)),
      md5: value => hostMd5(value),
      sha256: value => hostSha256(value),
    },
    zlib: {
      inflate: async data => Buffer.from(hostZlib(data, false)),
      deflate: async data => Buffer.from(hostZlib(data, true)),
    },
  };

  globalThis.fetch = (url, options = {}) => new Promise((resolve, reject) => {
    lx.request(String(url), options, (err, res) => {
      if (err) {
        reject(err);
        return;
      }
      resolve({
        url: res.url,
        ok: res.statusCode >= 200 && res.statusCode < 300,
        status: res.statusCode,
        statusText: res.statusMessage,
        headers: {
          get: name => {
            const k = String(name).toLowerCase();
            return Object.prototype.hasOwnProperty.call(res.headers, k) ? res.headers[k] : null;
          },
        },
        json: async () => JSON.parse(hostEncode(res.raw, 'utf8')),
        text: async () => hostEncode(res.raw, 'utf8'),
        arrayBuffer: async () => res.raw.buffer.slice(res.raw.byteOffset, res.raw.byteOffset + res.raw.byteLength),
      });
    });
  });

  return {
    invokeRequest(payload) {
      if (typeof requestHandler !== 'function') {
        throw new Error('no lx.on("request") handler registered');
      }
      return Promise.resolve(requestHandler(payload));
    },
    deliverHttp(id, errMessage, respMeta, rawBytes) {
      const cb = httpCallbacks.get(id);
      if (!cb) return;
      httpCallbacks.delete(id);
      if (errMessage !== null && errMessage !== undefined) {
        cb(new Error(String(errMessage)), null, null);
        return;
      }
      const resp = respMeta;
      resp.raw = Buffer.from(rawBytes);
      cb(null, resp, resp.body);
    },
    deliverTimer(id, isLast) {
      const entry = timerCallbacks.get(id);
      if (!entry) return;
      if (isLast) timerCallbacks.delete(id);
      entry.fn(...entry.args);
    },
    drainCancelledHttp() {
      let delivered = 0;
      for (const [id, cb] of Array.from(httpCallbacks.entries())) {
        if (delivered >= 256) break;
        httpCallbacks.delete(id);
        delivered++;
        try {
          cb(new Error('context canceled'), null, null);
        } catch (_) {}
      }
    },
    stringify(val) {
      return JSON.stringify(val);
    },
  };
})()
"#;
