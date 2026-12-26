//! 纯 Rust 受限 LX 音源脚本求值器：解析静态模板与 `lx.request(...)` 动态 API 端点并在网络策略内执行请求（对齐 G02）。

use std::collections::HashMap;

use serde_json::Value;

use crate::evaluator_models::EvaluatedMediaUrl;
use crate::network::{is_trial_audio_url, ScriptNetworkPolicy};
use crate::runtime::{JsHostError, LxUrlRequest};

/// 从 LX 脚本返回的对象中安全提取自定义 HTTP 请求头（过滤禁传头与控制字符）。
pub fn extract_headers_from_json(val: &Value) -> Vec<(String, String)> {
    let Some(map) = val.get("headers").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (k, v) in map.iter().take(16) {
        let key = k.trim();
        let Some(raw_val) = v.as_str() else {
            continue;
        };
        let value = raw_val.trim();
        if key.is_empty()
            || key.len() > 64
            || value.is_empty()
            || value.len() > 1024
            || key.chars().any(|c| c.is_control() || c == ':')
            || value.chars().any(char::is_control)
        {
            continue;
        }
        let lower = key.to_ascii_lowercase();
        if lower.starts_with("proxy-")
            || matches!(
                lower.as_str(),
                "host"
                    | "range"
                    | "if-range"
                    | "content-length"
                    | "transfer-encoding"
                    | "accept-encoding"
                    | "connection"
            )
        {
            continue;
        }
        out.push((key.to_owned(), value.to_owned()));
    }
    out
}

/// 解析脚本文本中的受限 HTTP 模板与 `lx.request(...)` 端点，结合当前曲目信息求值出可播放音频直链。
pub async fn evaluate_lx_music_url(
    script: &str,
    req: &LxUrlRequest,
    policy: &ScriptNetworkPolicy,
) -> Result<EvaluatedMediaUrl, JsHostError> {
    let vars = build_template_vars(req);

    // 1. 优先识别显式 `// @mock-url ...` 离线测试模板。
    for line in script.lines().take(64) {
        if let Some(raw_tpl) = line.trim().strip_prefix("// @mock-url") {
            let url = substitute_vars(raw_tpl.trim(), &vars);
            if !url.is_empty() {
                policy
                    .validate_url(&url)
                    .map_err(|e| JsHostError::Runtime(e.to_string()))?;
                if is_trial_audio_url(&url) {
                    return Err(JsHostError::Runtime("resolved URL is a preview/trial link".into()));
                }
                return Ok(EvaluatedMediaUrl {
                    url,
                    headers: Vec::new(),
                    resolved_via: "mock_url".into(),
                    raw: Value::Null,
                });
            }
        }
    }

    // 1.5 优先在可中断纯 Rust JS 虚拟机中执行动态 `lx.on('request', ...)` 处理器（含 `lx.request` 策略网络桥接）。
    let limits = crate::limits::JsExecutionLimits::default();
    let interrupted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    match crate::vm::run_dynamic_lx_request(script, req, policy, &limits, interrupted).await {
        Ok(val) => {
            let candidate_url = val
                .as_str()
                .map(str::to_owned)
                .or_else(|| extract_url_from_json(&val));
            if let Some(found_url) = candidate_url {
                if !found_url.is_empty()
                    && !is_trial_audio_url(&found_url)
                    && policy.validate_url(&found_url).is_ok()
                {
                    let headers = extract_headers_from_json(&val);
                    return Ok(EvaluatedMediaUrl {
                        url: found_url,
                        headers,
                        resolved_via: "js_vm_dynamic".into(),
                        raw: val,
                    });
                }
            }
        }
        Err(JsHostError::Interrupted) => return Err(JsHostError::Interrupted),
        Err(_) => {}
    }

    // 2. 回退提取脚本中声明的 `API_URL` / `lx.request(...)` HTTP 接口模板并通过受限策略请求上游。
    let candidates = extract_api_endpoints(script, &vars);
    let mut last_err = String::from("script did not yield a playable audio URL");
    for endpoint in candidates {
        let Ok(parsed) = policy.validate_url(&endpoint) else {
            last_err = format!("endpoint blocked by network policy");
            continue;
        };
        let mut headers = vec![(
            "User-Agent".to_owned(),
            "Mozilla/5.0 (compatible; GhostHand/2.0)".to_owned(),
        )];
        if let Some(api_key) = extract_js_string_const(script, &["API_KEY", "apiKey", "X-Request-Key"]) {
            headers.push(("X-Request-Key".to_owned(), api_key));
        }
        match policy
            .fetch_bytes(reqwest::Method::GET, parsed.as_str(), &headers, None)
            .await
        {
            Ok((status, _, body)) if (200..300).contains(&status) => {
                if let Ok(json_val) = serde_json::from_slice::<Value>(&body) {
                    if let Some(found_url) = extract_url_from_json(&json_val) {
                        policy
                            .validate_url(&found_url)
                            .map_err(|e| JsHostError::Runtime(e.to_string()))?;
                        if is_trial_audio_url(&found_url) {
                            last_err = "upstream returned trial/preview audio URL".into();
                            continue;
                        }
                        return Ok(EvaluatedMediaUrl {
                            url: found_url,
                            headers: Vec::new(),
                            resolved_via: "lx_request_json".into(),
                            raw: json_val,
                        });
                    }
                }
                if let Ok(text) = std::str::from_utf8(&body) {
                    let trimmed = text.trim();
                    if (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
                        && !is_trial_audio_url(trimmed)
                        && policy.validate_url(trimmed).is_ok()
                    {
                        return Ok(EvaluatedMediaUrl {
                            url: trimmed.to_owned(),
                            headers: Vec::new(),
                            resolved_via: "lx_request_text".into(),
                            raw: Value::String(trimmed.to_owned()),
                        });
                    }
                }
                last_err = "upstream response did not contain a valid audio URL".into();
            }
            Ok((status, _, _)) => {
                last_err = format!("upstream returned HTTP {status}");
            }
            Err(err) => {
                last_err = err.to_string();
            }
        }
    }

    Err(JsHostError::Runtime(last_err))
}

/// 构造曲目模板替换变量表（兼容 `{source}/{platform}`, `{songId}/{id}/{songmid}/{hash}`, `{quality}/{type}`）。
fn build_template_vars(req: &LxUrlRequest) -> HashMap<&'static str, String> {
    let mut vars = HashMap::new();
    vars.insert("platform", req.platform.clone());
    vars.insert("source", req.platform.clone());
    vars.insert("quality", req.quality.clone());
    vars.insert("type", req.quality.clone());

    let song_id = req
        .music_info
        .get("songmid")
        .or_else(|| req.music_info.get("hash"))
        .or_else(|| req.music_info.get("copyrightId"))
        .or_else(|| req.music_info.get("id"))
        .and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
        .unwrap_or_default();
    vars.insert("songId", song_id.clone());
    vars.insert("songmid", song_id.clone());
    vars.insert("id", song_id.clone());
    vars.insert("hash", song_id);
    vars
}

/// 在 URL 模板中安全替换 `{var}` 与 `${var}` 占位符。
fn substitute_vars(template: &str, vars: &HashMap<&'static str, String>) -> String {
    let mut out = template.to_owned();
    for (k, v) in vars {
        out = out.replace(&format!("${{{k}}}"), v);
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

/// 从脚本常量定义（如 `const API_URL = "..."`）与模板字面量提取候选上游接口 URL。
fn extract_api_endpoints(script: &str, vars: &HashMap<&'static str, String>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(base) = extract_js_string_const(script, &["API_URL", "apiUrl", "BASE_URL", "baseUrl"]) {
        let base_trim = base.trim_end_matches('/');
        let source = vars.get("source").map(String::as_str).unwrap_or("");
        let song_id = vars.get("songId").map(String::as_str).unwrap_or("");
        let quality = vars.get("quality").map(String::as_str).unwrap_or("flac");
        if base_trim.contains("{") || base_trim.contains("${") {
            out.push(substitute_vars(base_trim, vars));
        } else if !source.is_empty() && !song_id.is_empty() {
            out.push(format!("{base_trim}/url/{source}/{song_id}/{quality}"));
        }
    }
    for line in script.lines() {
        let trimmed = line.trim();
        if trimmed.contains("http://") || trimmed.contains("https://") {
            for quote in ['`', '\'', '"'] {
                let mut rest = trimmed;
                while let Some(start) = rest.find(quote) {
                    let after = &rest[start + 1..];
                    let Some(end) = after.find(quote) else { break };
                    let literal = &after[..end];
                    if (literal.starts_with("https://") || literal.starts_with("http://"))
                        && (literal.contains("${") || literal.contains('{'))
                    {
                        let expanded = substitute_vars(literal, vars);
                        if !expanded.contains("${") && !out.contains(&expanded) {
                            out.push(expanded);
                        }
                    }
                    rest = &after[end + 1..];
                }
            }
        }
    }
    out
}

/// 从简单 JS `const NAME = '...'` 声明中提取字符串常量。
fn extract_js_string_const(script: &str, names: &[&str]) -> Option<String> {
    for line in script.lines() {
        let trimmed = line.trim();
        for name in names {
            if let Some(pos) = trimmed.find(name) {
                let after = &trimmed[pos + name.len()..];
                let after = after.trim_start();
                if let Some(rhs) = after.strip_prefix('=').or_else(|| after.strip_prefix(':')) {
                    let rhs = rhs.trim_start();
                    for quote in ['\'', '"', '`'] {
                        if let Some(inner) = rhs.strip_prefix(quote) {
                            if let Some(end) = inner.find(quote) {
                                let val = inner[..end].trim();
                                if !val.is_empty() {
                                    return Some(val.to_owned());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

/// 从常见 LX 音源 API JSON 响应（`data` / `url` / `data.url`）中递归提取首个 HTTP(S) 音频直链。
fn extract_url_from_json(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if t.starts_with("https://") || t.starts_with("http://") {
            return Some(t.to_owned());
        }
    }
    if let Some(obj) = v.as_object() {
        for key in ["url", "data", "playUrl", "play_url", "src"] {
            if let Some(child) = obj.get(key) {
                if let Some(found) = extract_url_from_json(child) {
                    return Some(found);
                }
            }
        }
    }
    None
}
