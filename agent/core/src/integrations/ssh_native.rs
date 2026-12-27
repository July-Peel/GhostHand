//! Native SSH transport shared by Windows and Linux. No local shell, temporary
//! credentials or OpenSSH control sockets are involved in the relay.
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gh_protocol::{
    normalize_host_key_fingerprint, SshConnectPayload, E_SSH_AUTH_FAILED, E_SSH_DISCONNECTED,
    E_SSH_HOST_KEY_MISMATCH, E_SSH_HOST_KEY_UNCONFIRMED, E_SSH_KEEPALIVE_TIMEOUT,
    E_SSH_KEX_UNSUPPORTED, E_SSH_PRIVATE_KEY_INVALID, E_SSH_REMOTE_FAILED, SSH_AUTH_PASSWORD,
    SSH_AUTH_PRIVATE_KEY,
};
use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse as Challenge};
use russh::keys::{Algorithm, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, MethodKind};
use tokio::time::timeout;

pub(super) type SshClient = client::Handle<Verifier>;
pub(super) type SshChannel = Channel<client::Msg>;
type Observation = Arc<OnceLock<(String, Algorithm)>>;

pub(super) struct Verifier {
    expected: String,
    observation: Observation,
}

impl client::Handler for Verifier {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        presented: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = presented.public_key();
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let trusted = !self.expected.is_empty() && fingerprint == self.expected;
        let _ = self.observation.set((fingerprint, key.algorithm()));
        Ok(trusted)
    }
}

fn transport_error(error: russh::Error) -> &'static str {
    match error {
        russh::Error::NoCommonAlgo { .. } => E_SSH_KEX_UNSUPPORTED,
        russh::Error::UnsupportedAuthMethod => E_SSH_AUTH_FAILED,
        russh::Error::KeepaliveTimeout | russh::Error::InactivityTimeout => E_SSH_KEEPALIVE_TIMEOUT,
        _ => E_SSH_DISCONNECTED,
    }
}

/// Older pins may be for a non-default host key (e.g. RSA instead of Ed25519).
/// Only negotiate other supported key types before auth. Never replace the pin.
pub(super) async fn authenticate(
    req: &SshConnectPayload,
    observed: &mut String,
) -> Result<SshClient, &'static str> {
    let expected = normalize_host_key_fingerprint(&req.host_key_fp);
    let mut keys = russh::Preferred::default().key.into_owned();
    let mut handle = loop {
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(15));
        config.keepalive_max = 3;
        // A cancelled handshake can leave the library's key exchange task waiting
        // for bytes before authenticated keepalives are enabled.
        config.inactivity_timeout = Some(Duration::from_secs(75));
        config.nodelay = true;
        config.preferred.key = std::borrow::Cow::Owned(keys.clone());
        let observation = Arc::new(OnceLock::new());
        let verifier = Verifier {
            expected: expected.clone(),
            observation: observation.clone(),
        };
        let result =
            client::connect(Arc::new(config), (req.host.as_str(), req.port), verifier).await;
        let Some((fp, algorithm)) = observation.get() else {
            if !observed.is_empty() {
                return Err(E_SSH_HOST_KEY_MISMATCH);
            }
            return Err(result
                .err()
                .map(transport_error)
                .unwrap_or(E_SSH_DISCONNECTED));
        };
        observed.clone_from(fp);
        if expected.is_empty() {
            return Err(E_SSH_HOST_KEY_UNCONFIRMED);
        }
        if *fp == expected {
            break result.map_err(transport_error)?;
        }
        let before = keys.len();
        keys.retain(|k| {
            k != algorithm
                && !matches!(
                    (k, algorithm),
                    (Algorithm::Rsa { .. }, Algorithm::Rsa { .. })
                )
        });
        if keys.is_empty() || keys.len() == before {
            return Err(E_SSH_HOST_KEY_MISMATCH);
        }
    };
    let user = req.username.as_str();
    let success = match req.auth_kind.as_str() {
        SSH_AUTH_PASSWORD => {
            match handle
                .authenticate_password(user, req.secret.as_str())
                .await
                .map_err(transport_error)?
            {
                AuthResult::Success => true,
                AuthResult::Failure {
                    remaining_methods,
                    partial_success: false,
                } if !remaining_methods.contains(&MethodKind::Password)
                    && remaining_methods.contains(&MethodKind::KeyboardInteractive) =>
                {
                    // Single non-echo password prompt only. Do not retry a rejected password.
                    match handle
                        .authenticate_keyboard_interactive_start(user, None)
                        .await
                        .map_err(transport_error)?
                    {
                        Challenge::Success => true,
                        Challenge::InfoRequest { prompts, .. }
                            if prompts.len() == 1 && !prompts[0].echo =>
                        {
                            matches!(
                                handle
                                    .authenticate_keyboard_interactive_respond(vec![req
                                        .secret
                                        .clone()])
                                    .await
                                    .map_err(transport_error)?,
                                Challenge::Success
                            )
                        }
                        _ => false,
                    }
                }
                _ => false,
            }
        }
        SSH_AUTH_PRIVATE_KEY => {
            let key = russh::keys::decode_secret_key(&req.secret, None)
                .map_err(|_| E_SSH_PRIVATE_KEY_INVALID)?;
            let hash = if key.algorithm().is_rsa() {
                handle
                    .best_supported_rsa_hash()
                    .await
                    .map_err(transport_error)?
                    .flatten()
            } else {
                None
            };
            handle
                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await
                .map_err(transport_error)?
                .success()
        }
        _ => false,
    };
    if !success {
        return Err(E_SSH_AUTH_FAILED);
    }
    Ok(handle)
}

// Dropping a raw channel alone may leave the server-side command running.
// Use the library's stream close-on-drop guard on every early return/cancellation.
pub(super) struct ScopedChannel(pub Option<SshChannel>);

impl Drop for ScopedChannel {
    fn drop(&mut self) {
        if let Some(channel) = self.0.take() {
            drop(channel.into_stream());
        }
    }
}

impl ScopedChannel {
    pub async fn open(client: &SshClient) -> Result<Self, &'static str> {
        let channel = client.channel_open_session().await.map_err(|_| {
            if client.is_closed() {
                E_SSH_DISCONNECTED
            } else {
                E_SSH_REMOTE_FAILED
            }
        })?;
        Ok(Self(Some(channel)))
    }

    pub fn channel(&mut self) -> &mut SshChannel {
        self.0.as_mut().expect("owned SSH channel")
    }

    pub async fn accepted(&mut self) -> Result<(), &'static str> {
        loop {
            match self.channel().wait().await {
                Some(ChannelMsg::Success) => return Ok(()),
                Some(ChannelMsg::WindowAdjusted { .. }) => continue,
                _ => return Err(E_SSH_REMOTE_FAILED),
            }
        }
    }
}

pub(super) async fn sftp(client: &SshClient) -> Result<gh_files::RemoteSession, String> {
    let mut scoped = ScopedChannel::open(client).await?;
    scoped
        .channel()
        .request_subsystem(true, "sftp")
        .await
        .map_err(transport_error)?;
    scoped
        .accepted()
        .await
        .map_err(|_| gh_protocol::E_SSH_SFTP_UNAVAILABLE)?;
    let stream = scoped
        .0
        .take()
        .expect("accepted SFTP channel")
        .into_stream();
    gh_files::RemoteSession::from_stream(stream)
        .await
        .map_err(|_| gh_protocol::E_SSH_SFTP_UNAVAILABLE.into())
}

pub(super) async fn exec(
    client: &SshClient,
    command: &str,
    secs: u64,
) -> Result<(i32, String, String), String> {
    timeout(Duration::from_secs(secs.clamp(1, 600)), async {
        let mut scoped = ScopedChannel::open(client).await?;
        let channel = scoped.channel();
        channel.exec(true, command).await.map_err(transport_error)?;
        channel.eof().await.map_err(transport_error)?;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut status = None;
        const LIMIT: usize = gh_protocol::ssh_mcp::OUTPUT_LIMIT + 1;
        while let Some(msg) = channel.wait().await {
            let (buf, data) = match msg {
                ChannelMsg::Data { data } => (&mut stdout, data),
                ChannelMsg::ExtendedData { data, .. } => (&mut stderr, data),
                ChannelMsg::ExitStatus { exit_status } => {
                    status = Some(exit_status as i32);
                    continue;
                }
                ChannelMsg::ExitSignal { .. } => {
                    status = Some(-1);
                    continue;
                }
                ChannelMsg::Failure => return Err(E_SSH_REMOTE_FAILED.to_owned()),
                ChannelMsg::Close => break,
                _ => continue,
            };
            let n = data.len().min(LIMIT.saturating_sub(buf.len()));
            buf.extend_from_slice(&data[..n]);
        }
        Ok((
            status.ok_or(E_SSH_DISCONNECTED)?,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        ))
    })
    .await
    .map_err(|_| E_SSH_KEEPALIVE_TIMEOUT.to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::client::Handler;

    #[tokio::test]
    async fn sftp_stream_negotiates_v3_and_rejects_incompatible_servers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for version in [3, 4] {
            let (client, mut server) = tokio::io::duplex(128);
            let handshake = async {
                let mut init = [0; 9];
                server.read_exact(&mut init).await.unwrap();
                assert_eq!(init, [0, 0, 0, 5, 1, 0, 0, 0, 3]);
                server
                    .write_all(&[0, 0, 0, 5, 2, 0, 0, 0, version])
                    .await
                    .unwrap();
            };
            let (session, ()) =
                tokio::join!(gh_files::RemoteSession::from_stream(client), handshake);
            assert_eq!(session.is_ok(), version == 3);
        }
    }

    #[tokio::test]
    async fn discovery_rejects_before_auth_and_pins_match_openssh() {
        let raw = "AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ";
        let key = PublicKeyOrCertificate::from(russh::keys::parse_public_key_base64(raw).unwrap());
        let line = format!("host ssh-ed25519 {raw}");
        let (_, pin) = gh_protocol::select_ssh_host_key(line.as_bytes(), "").unwrap();
        for (expected, trusted) in [("", false), ("SHA256:other", false), (pin.as_str(), true)] {
            let mut verifier = Verifier {
                expected: expected.to_owned(),
                observation: Arc::new(OnceLock::new()),
            };
            assert_eq!(verifier.check_server_key(&key).await.unwrap(), trusted);
            assert_eq!(verifier.observation.get().unwrap().0, pin);
        }
    }
}
