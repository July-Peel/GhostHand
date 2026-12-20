//! HTTP CONNECT transport for the configured speech service. TLS validation stays
//! enabled for both the HTTPS proxy and the inner WSS connection.
use super::speech::upstream_error;
use super::speech::SpeechError;
use base64::{engine::general_purpose::STANDARD, Engine};
use percent_encoding::percent_decode_str;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{
    rustls::{pki_types::ServerName, ClientConfig, RootCertStore},
    TlsConnector,
};
use url::Url;

pub(super) trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}
pub(super) type Socket = Box<dyn Transport>;

async fn connect(url: &Url) -> Result<TcpStream, SpeechError> {
    let host = url
        .host_str()
        .ok_or_else(upstream_error)?
        .trim_matches(['[', ']']);
    TcpStream::connect((
        host,
        url.port_or_known_default().ok_or_else(upstream_error)?,
    ))
    .await
    .map_err(|_| upstream_error())
}

pub(super) async fn open(target: &Url, proxy: &str) -> Result<Socket, SpeechError> {
    if proxy.is_empty() {
        return Ok(Box::new(connect(target).await?));
    }
    let url = Url::parse(proxy).map_err(|_| upstream_error())?;
    let tcp = connect(&url).await?;
    let mut stream: Socket = match url.scheme() {
        "http" => Box::new(tcp),
        "https" => {
            let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let config = ClientConfig::builder_with_provider(std::sync::Arc::new(
                tokio_rustls::rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|_| upstream_error())?
            .with_root_certificates(roots)
            .with_no_client_auth();
            let name = ServerName::try_from(
                url.host_str()
                    .ok_or_else(upstream_error)?
                    .trim_matches(['[', ']'])
                    .to_owned(),
            )
            .map_err(|_| upstream_error())?;
            Box::new(
                TlsConnector::from(std::sync::Arc::new(config))
                    .connect(name, tcp)
                    .await
                    .map_err(|_| upstream_error())?,
            )
        }
        _ => return Err(upstream_error()),
    };
    let addr = format!(
        "{}:{}",
        target.host_str().ok_or_else(upstream_error)?,
        target.port_or_known_default().ok_or_else(upstream_error)?
    );
    let mut request = format!("CONNECT {addr} HTTP/1.1\r\nHost: {addr}\r\n");
    if !url.username().is_empty() {
        let mut credentials = percent_decode_str(url.username()).collect::<Vec<_>>();
        credentials.push(b':');
        credentials.extend(percent_decode_str(url.password().unwrap_or_default()));
        request.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            STANDARD.encode(credentials)
        ));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|_| upstream_error())?;
    let mut headers = Vec::new();
    while !headers.ends_with(b"\r\n\r\n") {
        if headers.len() >= 16384 {
            return Err(upstream_error());
        }
        headers.push(stream.read_u8().await.map_err(|_| upstream_error())?);
    }
    if !headers.starts_with(b"HTTP/1.1 200 ") && !headers.starts_with(b"HTTP/1.0 200 ") {
        return Err(upstream_error());
    }
    Ok(stream)
}
