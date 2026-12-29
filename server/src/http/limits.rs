//! Request size ceilings and security headers middleware.

use axum::body::Body;
use axum::http::{HeaderValue, Request};
use axum::middleware::Next;
use axum::response::Response;

pub const DEFAULT_JSON_LIMIT: usize = 16 << 10;
pub const MAX_CHAT_IMAGE_SIZE: usize = crate::workbench::attachments::MAX_IMAGE;
pub const MAX_MUSIC_JSON_LIMIT: usize = 6 * gh_protocol::MAX_MUSIC_SCRIPT + (32 << 10);

const CSP_HEADER: &str = "default-src 'self'; media-src 'self' blob:; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-src 'none'; script-src-attr 'none'; frame-ancestors 'none'; form-action 'self'";

pub async fn security_headers_middleware(req: Request<Body>, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/");
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(CSP_HEADER),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), geolocation=(), payment=(), usb=()"),
    );
    if is_api {
        headers.insert("cache-control", HeaderValue::from_static("no-store"));
    }
    resp
}
