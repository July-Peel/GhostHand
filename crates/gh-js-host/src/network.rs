//! Constrained script outbound HTTP policy: per-hop redirect validation, destination allowlist,
//! loopback/metadata blocking, and production log redaction (Stage 4 M01).

use std::net::{IpAddr, Ipv6Addr};

use thiserror::Error;
use url::Url;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScriptNetworkError {
    #[error("invalid script request URL")]
    InvalidUrl,
    #[error("unsupported URL scheme `{0}` (only http/https allowed)")]
    UnsupportedScheme(String),
    #[error("destination host `{0}` is blocked by script network policy")]
    DestinationBlocked(String),
    #[error("redirect limit exceeded (max {0} hops)")]
    TooManyRedirects(usize),
    #[error("response body exceeds limit ({0} bytes)")]
    ResponseTooLarge(usize),
    #[error("http transport failed: {0}")]
    Transport(String),
}

#[derive(Debug, Clone)]
pub struct ScriptNetworkPolicy {
    pub allowed_hosts: Vec<String>,
    pub max_redirects: usize,
    pub proxy_url: Option<String>,
    pub use_system_proxy: bool,
    pub allow_fake_ip: bool,
    pub max_response_bytes: usize,
    pub timeout_ms: u64,
}

impl Default for ScriptNetworkPolicy {
    fn default() -> Self {
        Self {
            allowed_hosts: Vec::new(),
            max_redirects: 5,
            proxy_url: None,
            use_system_proxy: false,
            allow_fake_ip: false,
            max_response_bytes: 2 << 20,
            timeout_ms: 15_000,
        }
    }
}

impl ScriptNetworkPolicy {
    /// 从标准 `GH_MUSIC_*` 环境变量构造脚本出网策略，默认保持严格的内网阻断与禁系统代理。
    pub fn from_env() -> Self {
        let allowed_hosts = std::env::var("GH_MUSIC_ALLOWED_HOSTS")
            .ok()
            .map(|raw| {
                raw.split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let proxy_url = std::env::var("GH_MUSIC_PROXY_URL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let use_system_proxy = std::env::var("GH_MUSIC_USE_SYSTEM_PROXY")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        let allow_fake_ip = std::env::var("GH_MUSIC_ALLOW_FAKE_IP")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        Self {
            allowed_hosts,
            proxy_url,
            use_system_proxy,
            allow_fake_ip,
            ..Self::default()
        }
    }

    pub fn validate_url(&self, raw: &str) -> Result<Url, ScriptNetworkError> {
        let parsed = Url::parse(raw).map_err(|_| ScriptNetworkError::InvalidUrl)?;
        let scheme = parsed.scheme();
        if scheme != "http" && scheme != "https" {
            return Err(ScriptNetworkError::UnsupportedScheme(scheme.to_owned()));
        }
        let host = parsed
            .host_str()
            .ok_or(ScriptNetworkError::InvalidUrl)?
            .to_ascii_lowercase();

        if is_blocked_host_with_fake_ip(&host, self.allow_fake_ip) {
            return Err(ScriptNetworkError::DestinationBlocked(host));
        }

        if !self.allowed_hosts.is_empty() {
            let permitted = self.allowed_hosts.iter().any(|allowed| {
                let a = allowed.trim().to_ascii_lowercase();
                !a.is_empty() && (host == a || host.ends_with(&format!(".{a}")))
            });
            if !permitted {
                return Err(ScriptNetworkError::DestinationBlocked(host));
            }
        }
        Ok(parsed)
    }

    /// 解析目标主机 DNS 并拒绝任何映射到回环、私网、云元数据或保留网段的地址。
    pub async fn validate_resolved_host(&self, url: &Url) -> Result<(), ScriptNetworkError> {
        let host = url
            .host_str()
            .ok_or(ScriptNetworkError::InvalidUrl)?
            .to_ascii_lowercase();
        if self.proxy_url.is_some() || self.use_system_proxy {
            return Ok(());
        }
        let port = url.port_or_known_default().unwrap_or(443);
        let addrs = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|e| ScriptNetworkError::Transport(e.to_string()))?;
        let mut saw_any = false;
        for addr in addrs {
            saw_any = true;
            if is_blocked_ip_with_fake_ip(addr.ip(), self.allow_fake_ip) {
                return Err(ScriptNetworkError::DestinationBlocked(host.clone()));
            }
        }
        if !saw_any {
            return Err(ScriptNetworkError::DestinationBlocked(host));
        }
        Ok(())
    }

    /// 构造遵循当前代理与超时策略的受限 HTTP 客户端（禁止自动重定向，由外层逐跳校验）。
    pub fn build_http_client(&self) -> Result<reqwest::Client, ScriptNetworkError> {
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_millis(self.timeout_ms.max(1000)));
        if let Some(ref proxy) = self.proxy_url {
            let p = reqwest::Proxy::all(proxy)
                .map_err(|e| ScriptNetworkError::Transport(e.to_string()))?;
            builder = builder.proxy(p);
        } else if !self.use_system_proxy {
            builder = builder.no_proxy();
        }
        builder
            .build()
            .map_err(|e| ScriptNetworkError::Transport(e.to_string()))
    }

    /// 按出网策略执行逐跳重定向校验与响应体上限控制的有界 HTTP 请求。
    pub async fn fetch_bytes(
        &self,
        method: reqwest::Method,
        initial_url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
    ) -> Result<(u16, reqwest::header::HeaderMap, Vec<u8>), ScriptNetworkError> {
        let client = self.build_http_client()?;
        let mut current = self.validate_url(initial_url)?;
        let max_hops = self.max_redirects.min(10);

        for hop in 0..=max_hops {
            self.validate_resolved_host(&current).await?;
            let mut req = client.request(method.clone(), current.clone());
            for (k, v) in headers {
                req = req.header(k.as_str(), v.as_str());
            }
            if let Some(ref payload) = body {
                req = req.body(payload.clone());
            }
            let mut resp = req
                .send()
                .await
                .map_err(|e| ScriptNetworkError::Transport(e.to_string()))?;
            let status = resp.status();
            if status.is_redirection() {
                if hop == max_hops {
                    return Err(ScriptNetworkError::TooManyRedirects(max_hops));
                }
                let loc = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or(ScriptNetworkError::InvalidUrl)?;
                let next = current
                    .join(loc)
                    .map_err(|_| ScriptNetworkError::InvalidUrl)?;
                current = self.validate_url(next.as_str())?;
                continue;
            }
            let resp_headers = resp.headers().clone();
            let mut out = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| ScriptNetworkError::Transport(e.to_string()))?
            {
                if out.len() + chunk.len() > self.max_response_bytes {
                    return Err(ScriptNetworkError::ResponseTooLarge(self.max_response_bytes));
                }
                out.extend_from_slice(&chunk);
            }
            return Ok((status.as_u16(), resp_headers, out));
        }
        Err(ScriptNetworkError::TooManyRedirects(max_hops))
    }
}

/// 检测音频直链是否带有已知试听/预览路径特征（对齐 Go `sandbox_request.go`）。
pub fn is_trial_audio_url(raw_url: &str) -> bool {
    let lower = raw_url.to_ascii_lowercase();
    lower.contains("/nf/resource/")
        || lower.contains("/preview/")
        || lower.contains("rs01.sycdn")
        || lower.contains("rs02.sycdn")
}

pub fn is_blocked_host(host: &str) -> bool {
    is_blocked_host_with_fake_ip(host, false)
}

/// 按是否允许代理 Fake-IP 网段（`198.18.0.0/15`）判定主机名或字面 IP 是否禁止访问。
pub fn is_blocked_host_with_fake_ip(host: &str, allow_fake_ip: bool) -> bool {
    if host == "localhost"
        || host.ends_with(".localhost")
        || host == "metadata.google.internal"
        || host == "metadata"
    {
        return true;
    }
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return is_blocked_ip_with_fake_ip(ip, allow_fake_ip);
    }
    false
}

pub fn is_blocked_ip(ip: IpAddr) -> bool {
    is_blocked_ip_with_fake_ip(ip, false)
}

/// 检查 IP 地址是否属于回环、私网、CGNAT、文档/基准或 IPv6 映射保留段（对齐 Go `isBlockedIP`）。
pub fn is_blocked_ip_with_fake_ip(ip: IpAddr, allow_fake_ip: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            let is_cgnat = a == 100 && (64..=127).contains(&b);
            let is_ietf_proto = a == 192 && b == 0 && c == 0;
            let is_benchmark_fake_ip = a == 198 && (b == 18 || b == 19);
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || is_cgnat
                || is_ietf_proto
                || (!allow_fake_ip && is_benchmark_fake_ip)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked_ip_with_fake_ip(IpAddr::V4(mapped), allow_fake_ip);
            }
            let seg = v6.segments();
            let is_nat64 = seg[0] == 0x0064 && seg[1] == 0xff9b;
            let is_6to4 = seg[0] == 0x2002;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_v6_link_local(v6)
                || is_v6_unique_local(v6)
                || is_nat64
                || is_6to4
                || v6 == "fd00:ec2::254".parse::<Ipv6Addr>().unwrap()
        }
    }
}

fn is_v6_link_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

fn is_v6_unique_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

/// Strip query strings, credentials, and fragments before writing any URL to production logs.
pub fn redact_url_for_log(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            u.to_string()
        }
        Err(_) => "<invalid-url>".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_metadata_and_loopback_and_redacts_query_tokens() {
        let policy = ScriptNetworkPolicy {
            allowed_hosts: vec![],
            max_redirects: 5,
            proxy_url: None,
            ..Default::default()
        };
        assert!(policy.validate_url("http://127.0.0.1:8080/api").is_err());
        assert!(policy.validate_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(policy.validate_url("http://100.64.0.1/internal").is_err());
        assert!(policy.validate_url("http://198.18.0.1/fake").is_err());
        assert!(policy.validate_url("file:///etc/passwd").is_err());
        assert!(policy.validate_url("https://music.example/api?token=secret").is_ok());
        assert!(is_trial_audio_url("https://cdn.example/nf/resource/trial.mp3"));
        assert_eq!(
            redact_url_for_log("https://user:pass@music.example/track?token=abc&sig=123#frag"),
            "https://music.example/track"
        );
    }
}
