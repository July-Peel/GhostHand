//! Core 控制器统一 TLS 配置工厂：在真实 HTTP 与 WSS 连接上强制执行 WebPKI + 叶证书指纹固定。

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, DigitallySignedStruct, Error as RustlsError, RootCertStore, SignatureScheme,
};
use tokio::net::TcpStream;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use crate::config::CoreConfig;
use crate::transport::connect::{verify_leaf_certificate_pin, websocket_url, ConnectError};
use crate::transport::tls_models::PinnedWebPkiVerifier;

/// 为控制端 HTTPS / WSS 连接构造统一的 `rustls::ClientConfig`，保留完整 WebPKI 校验证书链并在配置 `pin` 时强制比对叶证书指纹。
pub fn build_controller_tls_config(cfg: &CoreConfig) -> Result<ClientConfig, ConnectError> {
    let normalized_pin = cfg.pin.trim().replace(':', "").to_ascii_lowercase();
    if !normalized_pin.is_empty() {
        if !cfg.server.starts_with("https://") {
            return Err(ConnectError::TlsPinMismatch(
                "仅 HTTPS 控制端地址允许配置证书指纹".into(),
            ));
        }
        if normalized_pin.len() != 64 || hex::decode(&normalized_pin).is_err() {
            return Err(ConnectError::TlsPinMismatch(
                "无效的 64 位 SHA-256 证书指纹".into(),
            ));
        }
    }

    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    if normalized_pin.is_empty() {
        let tls = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| ConnectError::Ws(format!("tls protocol config failed: {e}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        return Ok(tls);
    }

    let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
        .build()
        .map_err(|e| ConnectError::Ws(format!("webpki verifier build failed: {e}")))?;

    let verifier = Arc::new(PinnedWebPkiVerifier {
        inner,
        expected_pin_hex: normalized_pin,
    });

    let tls = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ConnectError::Ws(format!("tls protocol config failed: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(tls)
}

/// 使用统一 TLS 固定策略建立到控制端的 WebSocket 连接。
pub async fn connect_controller_ws(
    cfg: &CoreConfig,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, ConnectError> {
    let ws_url = websocket_url(&cfg.server);
    let tls = build_controller_tls_config(cfg)?;
    let connector = Connector::Rustls(Arc::new(tls));
    let (stream, _) = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        tokio_tungstenite::connect_async_tls_with_config(&ws_url, None, false, Some(connector)),
    )
    .await
    .map_err(|_| ConnectError::Ws("controller websocket handshake timed out".into()))?
    .map_err(|e| ConnectError::Ws(format!("connect {ws_url}: {e}")))?;
    Ok(stream)
}

impl ServerCertVerifier for PinnedWebPkiVerifier {
    /// 先执行标准 WebPKI 证书链与主机名校验，再对叶证书执行恒定时间 SHA-256 指纹校验。
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let verified = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        if let Err(err) = verify_leaf_certificate_pin(&self.expected_pin_hex, end_entity.as_ref()) {
            return Err(RustlsError::General(err.to_string()));
        }
        Ok(verified)
    }

    /// 委托标准 WebPKI 校验器验证 TLS 1.2 握手签名。
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    /// 委托标准 WebPKI 校验器验证 TLS 1.3 握手签名。
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    /// 透传标准 WebPKI 校验器支持的签名算法列表。
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}
