//! Embedded Web 2.0 static assets and SPA navigation fallback matching Go `api.static`.

use std::fs;
use std::path::Path;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};

include!(concat!(env!("OUT_DIR"), "/embedded_web.rs"));

pub fn is_registered_spa_route(path: &str) -> bool {
    if path.is_empty() || path == "chat" || path == "settings" || path == "devices/new" {
        return true;
    }
    let trimmed = path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() == 2 && parts[0] == "settings" {
        return matches!(
            parts[1],
            "model" | "storage" | "security" | "account" | "mcp" | "audio" | "probe"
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

fn load_asset(web_dir: Option<&Path>, rel: &str) -> Option<Vec<u8>> {
    if let Some(dir) = web_dir {
        if !rel.contains("..") {
            let full = dir.join(rel);
            if full.is_file() {
                if let Ok(bytes) = fs::read(full) {
                    return Some(bytes);
                }
            }
        }
    }
    get_embedded_web(rel).map(|slice| slice.to_vec())
}

pub fn serve_static_request(
    method: &Method,
    raw_path: &str,
    headers: &HeaderMap,
    web_dir: Option<&Path>,
) -> Response {
    let path = raw_path.trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let pwa = matches!(path, "manifest.webmanifest" | "sw.js" | "icon.svg" | "theme-init.js");
    let is_asset = path.starts_with("assets/");
    let is_spa = !pwa && !is_asset && is_registered_spa_route(path);

    if !pwa && !is_asset && !is_spa {
        return StatusCode::NOT_FOUND.into_response();
    }
    if is_spa && !path.is_empty() && !accepts_html_navigation(method, headers) {
        return StatusCode::NOT_FOUND.into_response();
    }

    let lookup = if is_spa { "index.html" } else { path };
    let Some(bytes) = load_asset(web_dir, lookup) else {
        if is_spa {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "Web 产物尚未嵌入，请先构建 server/web。",
            )
                .into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    };

    let content_type = if lookup == "manifest.webmanifest" {
        "application/manifest+json"
    } else if lookup == "index.html" {
        "text/html; charset=utf-8"
    } else {
        mime_guess::from_path(lookup)
            .first_raw()
            .unwrap_or("application/octet-stream")
    };

    let cache_control = if is_spa || pwa {
        "no-cache"
    } else {
        "public, max-age=31536000, immutable"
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
    resp
}
