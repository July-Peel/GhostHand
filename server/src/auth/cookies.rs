//! Session cookie parsing and Set-Cookie header formatting (`__Host-ghosthand` / `ghosthand`).

use axum::http::HeaderMap;

pub fn is_https_request(headers: &HeaderMap, secure_origin: bool) -> bool {
    if secure_origin {
        return true;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().eq_ignore_ascii_case("https"))
        .unwrap_or(false)
}

pub fn cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-ghosthand"
    } else {
        "ghosthand"
    }
}

pub fn extract_session_cookie(headers: &HeaderMap, secure: bool) -> Option<String> {
    let target = cookie_name(secure);
    for raw in headers.get_all(axum::http::header::COOKIE) {
        let Ok(s) = raw.to_str() else { continue };
        for pair in s.split(';') {
            let mut parts = pair.trim().splitn(2, '=');
            let name = parts.next().unwrap_or("").trim();
            let val = parts.next().unwrap_or("").trim();
            if name == target && !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

pub fn build_set_cookie(token: &str, max_age_secs: i64, secure: bool) -> String {
    let name = cookie_name(secure);
    let mut header = format!(
        "{name}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age_secs}"
    );
    if secure {
        header.push_str("; Secure");
    }
    header
}
