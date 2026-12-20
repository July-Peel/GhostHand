//! WebDAV storage. Never include remote URLs, credentials or response bodies in errors.
use super::WebDavSettingsDto;
use reqwest::{Client, Method, Response, StatusCode};
use std::time::Duration;
use url::Url;

pub(crate) fn endpoint(raw: &str) -> Result<Url, String> {
    let bad = "服务地址必须是无凭据、查询参数或片段的 HTTP/HTTPS 地址。";
    let url = Url::parse(raw).map_err(|_| bad)?;
    if raw.len() > 2048
        || raw.chars().any(char::is_control)
        || !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(bad.into());
    }
    Ok(url)
}

pub(crate) fn valid_key(key: &str) -> bool {
    key.len() <= 256
        && key.split('/').count() <= 4
        && key.split('/').all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && !part.ends_with('.')
        })
}

pub(crate) struct Dav {
    base: String,
    config: WebDavSettingsDto,
    client: Client,
}

async fn bounded(mut res: Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| "读取 WebDAV 响应失败。")? {
        if chunk.len() > limit - bytes.len() {
            return Err("WebDAV 响应超过限制。".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

impl Dav {
    pub fn new(config: WebDavSettingsDto) -> Result<Self, String> {
        let base = endpoint(&config.url)?
            .as_str()
            .trim_end_matches('/')
            .to_owned();
        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "无法初始化 WebDAV 客户端。")?;
        Ok(Self {
            base,
            config,
            client,
        })
    }

    async fn send(&self, method: &str, url: &str, body: Vec<u8>) -> Result<Response, String> {
        let mut req = self.client.request(
            Method::from_bytes(method.as_bytes()).map_err(|_| "无效的请求方法。")?,
            url,
        );
        if !self.config.username.is_empty() {
            req = req.basic_auth(&self.config.username, Some(&self.config.password));
        }
        req = match method {
            "PROPFIND" => req
                .header("Depth", "0")
                .header("Content-Type", "application/xml; charset=utf-8")
                .body(r#"<propfind xmlns="DAV:"><prop><resourcetype/></prop></propfind>"#),
            "PUT" => req.header("Content-Type", "image/jpeg").body(body),
            _ => req,
        };
        req.send()
            .await
            .map_err(|_| "无法连接 WebDAV 服务。".into())
    }

    async fn exists(&self, url: &str) -> Result<bool, String> {
        let r = self.send("PROPFIND", &format!("{url}/"), vec![]).await?;
        if r.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if r.status() != StatusCode::MULTI_STATUS {
            return Err(format!("WebDAV 目录检查失败，HTTP {}", r.status()));
        }
        let xml = bounded(r, 128 << 10).await?;
        let err = "WebDAV 返回的目录属性无效。";
        let doc = roxmltree::Document::parse(std::str::from_utf8(&xml).map_err(|_| err)?)
            .map_err(|_| err)?;
        let root = doc.root_element();
        if !root.has_tag_name(("DAV:", "multistatus")) {
            return Err(err.into());
        }
        for item in root
            .children()
            .filter(|n| n.has_tag_name(("DAV:", "response")))
        {
            for part in item.children() {
                let status = |n: roxmltree::Node<'_, '_>, code: &str| {
                    n.text().unwrap_or("").split_whitespace().nth(1) == Some(code)
                };
                if part.has_tag_name(("DAV:", "status")) && status(part, "404") {
                    return Ok(false);
                }
                if part.has_tag_name(("DAV:", "propstat"))
                    && part
                        .children()
                        .any(|n| n.has_tag_name(("DAV:", "status")) && status(n, "200"))
                    && part.descendants().any(|n| {
                        n.has_tag_name(("DAV:", "resourcetype"))
                            && n.children().any(|v| v.has_tag_name(("DAV:", "collection")))
                    })
                {
                    return Ok(true);
                }
            }
        }
        Err(err.into())
    }

    pub async fn prepare(&self, dir: &str) -> Result<(), String> {
        let mut url = self.base.clone();
        if !dir.is_empty() {
            if !valid_key(dir) {
                return Err("无效的 WebDAV 目录。".into());
            }
            url.push('/');
            url.push_str(dir);
        }
        tokio::time::timeout(Duration::from_secs(12), async {
            let mut parents = Vec::new();
            loop {
                if self.exists(&url).await? {
                    break;
                }
                if endpoint(&url)?.path() == "/" {
                    return Err("WebDAV 根目录不可用。".into());
                }
                let status = self.send("MKCOL", &url, vec![]).await?.status();
                match status {
                    StatusCode::CREATED => break,
                    StatusCode::METHOD_NOT_ALLOWED if self.exists(&url).await? => break,
                    StatusCode::CONFLICT => {
                        let parent = url.rsplit_once('/').ok_or("目录路径无效。")?.0.to_owned();
                        parents.push(url);
                        url = parent;
                    }
                    _ => return Err(format!("WebDAV 创建目录失败，HTTP {status}")),
                }
            }
            for child in parents.into_iter().rev() {
                let status = self.send("MKCOL", &child, vec![]).await?.status();
                if status != StatusCode::CREATED
                    && !(status == StatusCode::METHOD_NOT_ALLOWED && self.exists(&child).await?)
                {
                    return Err(format!("WebDAV 创建目录失败，HTTP {status}"));
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| "WebDAV 目录准备超时。")?
    }

    pub async fn object(
        &self,
        method: &str,
        key: &str,
        data: Vec<u8>,
        limit: usize,
    ) -> Result<Vec<u8>, String> {
        if !valid_key(key) {
            return Err("无效的 WebDAV 对象路径。".into());
        }
        let res = self
            .send(method, &format!("{}/{key}", self.base), data)
            .await?;
        if method == "DELETE" && res.status() == StatusCode::NOT_FOUND {
            return Ok(vec![]);
        }
        if !res.status().is_success() {
            return Err(format!("WebDAV 请求失败，HTTP {}", res.status()));
        }
        if method == "GET" {
            bounded(res, limit).await
        } else {
            Ok(vec![])
        }
    }
}
