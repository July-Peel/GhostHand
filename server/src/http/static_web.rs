//! Dynamic UI theme static asset serving, SPA fallback, and anti-lockout recovery routes.

use std::fs;
use std::path::{Component, Path, PathBuf};

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::themes::{ThemeManager, BUILTIN_DEFAULT_SHORT};

include!(concat!(env!("OUT_DIR"), "/embedded_web.rs"));

const THEME_OVERRIDE_COOKIE: &str = "gh_theme_override";

pub fn is_registered_spa_route(path: &str) -> bool {
    if path.is_empty() || path == "chat" || path == "settings" || path == "devices/new" {
        return true;
    }
    let trimmed = path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() == 2 && parts[0] == "settings" {
        return matches!(
            parts[1],
            "model" | "storage" | "security" | "account" | "mcp" | "audio" | "probe" | "appearance"
        );
    }
    if parts.len() == 2 && parts[0] == "devices" && !parts[1].is_empty() {
        return true;
    }
    if parts.len() == 3 && parts[0] == "devices" && !parts[1].is_empty() && parts[1] != "new" {
        return matches!(parts[2], "chat" | "probe" | "terminal" | "files" | "music");
    }
    false
}

pub fn has_default_theme_override_cookie(headers: &HeaderMap) -> bool {
    for hdr in headers.get_all(header::COOKIE) {
        let Ok(raw) = hdr.to_str() else { continue };
        for part in raw.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix(&format!("{THEME_OVERRIDE_COOKIE}=")) {
                if val.trim() == BUILTIN_DEFAULT_SHORT {
                    return true;
                }
            }
        }
    }
    false
}

fn query_param<'a>(query: Option<&'a str>, name: &str) -> Option<&'a str> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == name {
                return Some(v);
            }
        }
    }
    None
}

fn accepts_html_navigation(method: &Method, headers: &HeaderMap) -> bool {
    if method != Method::GET && method != Method::HEAD {
        return false;
    }
    if headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false)
    {
        return false;
    }
    match headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) {
        None | Some("") => true,
        Some(accept) => accept.contains("text/html") || accept.contains("*/*"),
    }
}

fn safe_rel_path(rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.contains('\\') || rel.contains('\0') {
        return None;
    }
    let mut out = PathBuf::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn read_file_confined(root: &Path, rel: &str) -> Option<Vec<u8>> {
    let clean = safe_rel_path(rel)?;
    let canon_root = fs::canonicalize(root).ok()?;
    let candidate = canon_root.join(&clean);
    let canon_file = fs::canonicalize(&candidate).ok()?;
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return None;
    }
    fs::read(canon_file).ok()
}

fn load_builtin_asset(web_dir: Option<&Path>, rel: &str) -> Option<Vec<u8>> {
    if let Some(dir) = web_dir {
        if let Some(bytes) = read_file_confined(dir, rel) {
            return Some(bytes);
        }
    }
    get_embedded_web(rel).map(|slice| slice.to_vec())
}

fn build_override_cookie(value: &str, max_age: i64, secure: bool) -> String {
    let mut cookie = format!(
        "{THEME_OVERRIDE_COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}"
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn respond_bytes(
    method: &Method,
    lookup: &str,
    bytes: Vec<u8>,
    is_html: bool,
    extra_cookie: Option<String>,
) -> Response {
    let content_type = if lookup == "manifest.webmanifest" {
        "application/manifest+json"
    } else if lookup == "index.html" || is_html {
        "text/html; charset=utf-8"
    } else {
        mime_guess::from_path(lookup)
            .first_raw()
            .unwrap_or("application/octet-stream")
    };

    let is_hashed_asset = lookup.starts_with("assets/") && !is_html;
    let cache_control = if is_hashed_asset {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache, must-revalidate"
    };

    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };

    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    if let Some(cookie) = extra_cookie {
        if let Ok(val) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().append(header::SET_COOKIE, val);
        }
    }
    resp
}

/// Serve static assets from the active theme pack (or built-in default theme on fallback/override).
pub fn serve_static_request(
    method: &Method,
    raw_path: &str,
    raw_query: Option<&str>,
    headers: &HeaderMap,
    web_dir: Option<&Path>,
    themes: &ThemeManager,
    secure_cookie: bool,
) -> Response {
    let path = raw_path.trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return StatusCode::NOT_FOUND.into_response();
    }

    // Handle anti-lockout /_builtin prefix: redirect to clean SPA path with default theme override cookie.
    if path == "_builtin" || path.starts_with("_builtin/") {
        let rest = path.strip_prefix("_builtin").unwrap_or("");
        let target = if rest.is_empty() { "/" } else { rest };
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::TEMPORARY_REDIRECT;
        if let Ok(loc) = HeaderValue::from_str(target) {
            resp.headers_mut().insert(header::LOCATION, loc);
        }
        let cookie = build_override_cookie(BUILTIN_DEFAULT_SHORT, 86400, secure_cookie);
        if let Ok(val) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().append(header::SET_COOKIE, val);
        }
        return resp;
    }

    // Handle explicit ?theme=default / ?theme=active query switches on navigation.
    let mut extra_cookie: Option<String> = None;
    let mut force_builtin_override = has_default_theme_override_cookie(headers);
    if accepts_html_navigation(method, headers) {
        match query_param(raw_query, "theme") {
            Some("default") => {
                force_builtin_override = true;
                extra_cookie = Some(build_override_cookie(
                    BUILTIN_DEFAULT_SHORT,
                    86400,
                    secure_cookie,
                ));
            }
            Some("active") | Some("clear") => {
                force_builtin_override = false;
                extra_cookie = Some(build_override_cookie("", 0, secure_cookie));
            }
            _ => {}
        }
    }

    let active_short = themes.active_short();
    let use_builtin = themes.force_default()
        || force_builtin_override
        || active_short == BUILTIN_DEFAULT_SHORT;

    // 1. Try active external theme pack if enabled and healthy on disk.
    if !use_builtin {
        if let Some(dist_dir) = themes.theme_dist_dir(&active_short) {
            if !path.is_empty() {
                if let Some(bytes) = read_file_confined(&dist_dir, path) {
                    return respond_bytes(method, path, bytes, false, extra_cookie);
                }
            }
            if accepts_html_navigation(method, headers) {
                if let Some(bytes) = read_file_confined(&dist_dir, "index.html") {
                    return respond_bytes(method, "index.html", bytes, true, extra_cookie);
                }
            }
            return StatusCode::NOT_FOUND.into_response();
        }
    }

    // 2. Serve built-in default Maofan theme (GH_WEB_DIR -> embedded_web).
    if !path.is_empty() {
        if let Some(bytes) = load_builtin_asset(web_dir, path) {
            return respond_bytes(method, path, bytes, false, extra_cookie);
        }
    }

    let is_spa = is_registered_spa_route(path);
    if !is_spa {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !path.is_empty() && !accepts_html_navigation(method, headers) {
        return StatusCode::NOT_FOUND.into_response();
    }

    let Some(bytes) = load_builtin_asset(web_dir, "index.html") else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Web 产物尚未嵌入，请先构建 server/web。",
        )
            .into_response();
    };
    respond_bytes(method, "index.html", bytes, true, extra_cookie)
}

/// Zero-JS server-rendered recovery page (`/_recovery`) so a broken third-party theme can never lock out the admin.
pub fn render_recovery_page(active_theme: &str, override_active: bool) -> Response {
    let escaped = active_theme
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let status_note = if override_active {
        "当前浏览器会话已启用「内置默认主题」安全回退。"
    } else {
        "如果第三方主题白屏或无法进入设置页，可点击下方按钮立即回退至内置 Maofan 默认主题。"
    };
    let html = format!(
        r##"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>GhostHand 主题安全恢复</title>
<style>
  body {{ margin: 0; min-height: 100vh; display: flex; align-items: center; justify-content: center; background: #f4f6f9; color: #1f2328; font: 14px/1.6 system-ui, -apple-system, "PingFang SC", "Microsoft YaHei", sans-serif; padding: 20px; box-sizing: border-box; }}
  .card {{ width: min(460px, 100%); background: #fff; border: 1px solid #e6eaf0; border-radius: 18px; padding: 26px 28px; box-shadow: 0 10px 30px rgba(15, 23, 42, 0.06); }}
  h1 {{ margin: 0 0 8px; font-size: 20px; font-weight: 700; letter-spacing: -0.3px; }}
  p {{ margin: 0 0 14px; color: #6e7781; font-size: 13px; }}
  .pill {{ display: inline-block; padding: 3px 10px; border-radius: 999px; background: #e6f6fa; color: #117a8c; font-size: 12px; font-weight: 600; margin-bottom: 14px; }}
  .actions {{ display: flex; flex-direction: column; gap: 10px; margin-top: 18px; }}
  a.btn {{ display: block; text-align: center; text-decoration: none; padding: 10px 16px; border-radius: 10px; font-weight: 600; font-size: 13.5px; border: 1px solid #e6eaf0; color: #1f2328; background: #fff; }}
  a.btn.primary {{ background: #2c2f34; color: #fff; border-color: transparent; }}
</style>
</head>
<body>
  <div class="card">
    <h1>GhostHand 主题安全恢复</h1>
    <div class="pill">当前全局主题：{escaped}</div>
    <p>{status_note}</p>
    <div class="actions">
      <a class="btn primary" href="/_builtin/settings/appearance">进入内置主题管理页（推荐）</a>
      <a class="btn" href="/?theme=default">仅当前浏览器临时回退内置主题</a>
      <a class="btn" href="/?theme=active">取消回退，恢复当前启用主题</a>
    </div>
  </div>
</body>
</html>"##
    );
    let mut resp = Response::new(Body::from(html));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    resp
}
