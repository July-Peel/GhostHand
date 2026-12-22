//! Go-compatible key loaders:
//! - `GH_DATA_DIR/settings.key` (32-byte AES-256-GCM key, `[12B nonce][ciphertext+16B tag]`)
//! - `GH_DATA_DIR/agents/ed25519.key` (32-byte Ed25519 seed)
//! - `GH_DATA_DIR/agents/node.key` (or `GH_NODE_KEY` env var)

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;

use crate::db::SqliteStore;

#[derive(Debug, Error)]
pub enum KeyError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database error: {0}")]
    Db(#[from] crate::db::DbError),
    #[error("missing settings.key for existing encrypted credentials")]
    MissingSettingsKey,
    #[error("settings.key must contain exactly 32 bytes")]
    InvalidSettingsKeyLength,
    #[error("invalid encrypted credential payload")]
    DecryptFailed,
    #[error("encryption failed")]
    EncryptFailed,
    #[error("agents/ed25519.key must contain exactly 32 bytes")]
    InvalidSigningKey,
    #[error("existing paired devices require the original agents/ed25519.key and node.key or GH_NODE_KEY")]
    MissingAgentKeys,
    #[error("node access key must contain 12-128 non-whitespace bytes")]
    InvalidNodeKey,
    #[error("node key is managed by GH_NODE_KEY and cannot be rotated via API")]
    NodeKeyManagedByEnv,
}

fn has_encrypted_rows(conn: &rusqlite::Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM integration_settings WHERE secret IS NOT NULL)
             OR EXISTS(SELECT 1 FROM attachments WHERE storage_ref IS NOT NULL)
             OR EXISTS(SELECT 1 FROM chat_attachment_deletions WHERE storage_ref IS NOT NULL)
             OR EXISTS(SELECT 1 FROM device_rdp_credentials)
             OR EXISTS(SELECT 1 FROM device_ssh_credentials)",
        [], |r| r.get(0),
    )
}

fn validate_node_key(key: &str) -> Result<(), KeyError> {
    if !(12..=128).contains(&key.len()) || key.chars().any(|c| c.is_whitespace() || c == '\0') {
        return Err(KeyError::InvalidNodeKey);
    }
    Ok(())
}

/// Fail before migration or key creation if a data directory is incomplete.
pub(crate) fn preflight_keys(dir: &Path, env_key: Option<&str>) -> Result<(), KeyError> {
    if let Some(key) = env_key { validate_node_key(key)?; }
    let path = dir.join("ghosthand.db");
    if !path.try_exists()? { return Ok(()); }
    let db = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(crate::db::DbError::Sqlite)?;
    let version: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(crate::db::DbError::Sqlite)?;
    if !(crate::db::MAIN_LEGACY_VERSION..=crate::db::MAIN_TARGET_VERSION).contains(&version) { return Ok(()); }
    let settings = dir.join("settings.key");
    if settings.try_exists()? {
        if fs::metadata(settings)?.len() != 32 { return Err(KeyError::InvalidSettingsKeyLength); }
    } else if has_encrypted_rows(&db).map_err(crate::db::DbError::Sqlite)? {
        return Err(KeyError::MissingSettingsKey);
    }
    let paired: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM device_credentials)", [], |r| r.get(0))
        .map_err(crate::db::DbError::Sqlite)?;
    let signing = dir.join("agents/ed25519.key");
    let node = dir.join("agents/node.key");
    if paired && (!signing.try_exists()? || (env_key.is_none() && !node.try_exists()?)) {
        return Err(KeyError::MissingAgentKeys);
    }
    if signing.try_exists()? && fs::metadata(signing)?.len() != 32 {
        return Err(KeyError::InvalidSigningKey);
    }
    if env_key.is_none() && node.try_exists()? {
        validate_node_key(fs::read_to_string(node)?.trim())?;
    }
    Ok(())
}

#[derive(Clone)]
pub struct SettingsCipher {
    cipher: Aes256Gcm,
}

impl SettingsCipher {
    pub async fn load_or_create(main: &SqliteStore, data_dir: &Path) -> Result<Self, KeyError> {
        let key_path = data_dir.join("settings.key");
        let raw_key = match fs::read(&key_path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Mirror Go `settings.loadKey`: refuse to create a fresh key if encrypted rows exist!
                let has_credentials = main.read(has_encrypted_rows).await?;
                if has_credentials {
                    return Err(KeyError::MissingSettingsKey);
                }
                let mut key = vec![0u8; 32];
                rand::thread_rng().fill_bytes(&mut key);
                write_secret_file(&key_path, &key)?;
                key
            }
            Err(err) => return Err(KeyError::Io(err)),
        };

        if raw_key.len() != 32 {
            return Err(KeyError::InvalidSettingsKeyLength);
        }
        let cipher = Aes256Gcm::new_from_slice(&raw_key)
            .map_err(|_| KeyError::InvalidSettingsKeyLength)?;
        Ok(Self { cipher })
    }

    pub fn seal(&self, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, KeyError> {
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ct = self
            .cipher
            .encrypt(nonce, Payload { msg: plain, aad })
            .map_err(|_| KeyError::EncryptFailed)?;
        let mut out = Vec::with_capacity(12 + ct.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn open(&self, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, KeyError> {
        if sealed.len() < 12 + 16 {
            return Err(KeyError::DecryptFailed);
        }
        let (nonce_bytes, ct) = sealed.split_at(12);
        let nonce = Nonce::from_slice(nonce_bytes);
        self.cipher
            .decrypt(nonce, Payload { msg: ct, aad })
            .map_err(|_| KeyError::DecryptFailed)
    }
}

pub struct AgentKeys {
    agents_dir: PathBuf,
    signing_key: SigningKey,
    node_key: RwLock<String>,
    node_key_managed_by_env: bool,
}

impl AgentKeys {
    pub fn load_or_create(data_dir: &Path, node_key_env: Option<String>) -> Result<Self, KeyError> {
        let agents_dir = data_dir.join("agents");
        for sub in [
            "",
            "logs",
            "packages",
            "windows-install",
            "linux-install",
            "android-install",
            "core-updates",
        ] {
            fs::create_dir_all(agents_dir.join(sub))?;
        }

        let ed_path = agents_dir.join("ed25519.key");
        let signing_key = match fs::read(&ed_path) {
            Ok(bytes) => {
                let seed: [u8; 32] = bytes
                    .try_into()
                    .map_err(|_| KeyError::InvalidSigningKey)?;
                SigningKey::from_bytes(&seed)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let mut seed = [0u8; 32];
                rand::thread_rng().fill_bytes(&mut seed);
                write_secret_file(&ed_path, &seed)?;
                SigningKey::from_bytes(&seed)
            }
            Err(err) => return Err(KeyError::Io(err)),
        };

        let (node_key, managed_by_env) = if let Some(env_val) = node_key_env {
            (env_val, true)
        } else {
            let node_path = agents_dir.join("node.key");
            let key = match fs::read_to_string(&node_path) {
                Ok(text) => {
                    validate_node_key(text.trim())?;
                    text.trim().to_owned()
                }
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(KeyError::Io(err)),
                Err(_) => {
                    let generated = generate_node_key();
                    write_secret_file(&node_path, generated.as_bytes())?;
                    generated
                }
            };
            (key, false)
        };

        Ok(Self {
            agents_dir,
            signing_key,
            node_key: RwLock::new(node_key),
            node_key_managed_by_env: managed_by_env,
        })
    }

    /// 返回与密钥根目录严格隔离的旧版发行包目录（`agents/packages`），禁止访问含 `ed25519.key`/`node.key` 的上级目录。
    pub fn packages_dir(&self) -> PathBuf {
        self.agents_dir.join("packages")
    }

    /// 返回与密钥根目录隔离的 Core 热更新包目录（`agents/core-updates`）。
    pub fn core_updates_dir(&self) -> PathBuf {
        self.agents_dir.join("core-updates")
    }

    /// 返回与密钥根目录隔离的节点诊断日志目录（`agents/logs`）。
    pub fn logs_dir(&self) -> PathBuf {
        self.agents_dir.join("logs")
    }

    /// 返回 Windows 安装包隔离目录（`agents/windows-install`）。
    pub fn windows_install_dir(&self) -> PathBuf {
        self.agents_dir.join("windows-install")
    }

    /// 返回 Linux 安装包隔离目录（`agents/linux-install`）。
    pub fn linux_install_dir(&self) -> PathBuf {
        self.agents_dir.join("linux-install")
    }

    /// 返回 Android 安装包隔离目录（`agents/android-install`）。
    pub fn android_install_dir(&self) -> PathBuf {
        self.agents_dir.join("android-install")
    }

    /// 使用恒定时间比较校验安装分发接口的 `Bearer <base64(node_key)>` 令牌（对齐 Go `requireWindowsInstallKey`/`requireLinuxInstallKey`）。
    pub fn verify_install_bearer_key(&self, bearer: &str) -> bool {
        let expected = STANDARD.encode(self.node_key().as_bytes());
        expected.len() == bearer.len()
            && bool::from(expected.as_bytes().ct_eq(bearer.as_bytes()))
    }

    /// 计算与旧版 Go `Service.audioSignature` 一致的音源脚本拉取 HMAC-SHA256 签名。
    pub fn sign_audio_script_ticket(
        &self,
        device_id: &str,
        source_id: &str,
        sha256: &str,
        operation: &str,
        nonce: &str,
        expires: &str,
    ) -> String {
        let msg = format!(
            "music-source-v2\n{device_id}\n{source_id}\n{sha256}\n{operation}\n{nonce}\n{expires}"
        );
        hmac_sha256_hex(&self.signing_key.to_bytes(), msg.as_bytes())
    }

    /// 以恒定时间校验音源脚本拉取请求的 HMAC-SHA256 签名。
    #[allow(clippy::too_many_arguments)]
    pub fn verify_audio_script_signature(
        &self,
        device_id: &str,
        source_id: &str,
        sha256: &str,
        operation: &str,
        nonce: &str,
        expires: &str,
        signature: &str,
    ) -> bool {
        let expected =
            self.sign_audio_script_ticket(device_id, source_id, sha256, operation, nonce, expires);
        expected.len() == signature.len()
            && bool::from(expected.as_bytes().ct_eq(signature.as_bytes()))
    }

    /// 派生与 Go `agents/service.go::rotate` 完全一致的确定性 30 天设备轮换令牌。
    pub fn derive_rotation_token(&self, device_id: &str, cur_hash: &str, rotated_at: i64) -> String {
        let msg = format!("ghosthand-token-v1\n{device_id}\n{cur_hash}\n{rotated_at}");
        let raw = hmac_sha256_bytes(&self.signing_key.to_bytes(), msg.as_bytes());
        URL_SAFE_NO_PAD.encode(raw)
    }

    pub fn update_public_key_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.signing_key.verifying_key().to_bytes())
    }

    pub fn sign_bytes(&self, payload: &[u8]) -> String {
        let sig = self.signing_key.sign(payload);
        URL_SAFE_NO_PAD.encode(sig.to_bytes())
    }

    pub fn node_key(&self) -> String {
        self.node_key.read().expect("node_key lock").clone()
    }

    pub fn node_key_managed_by_env(&self) -> bool {
        self.node_key_managed_by_env
    }

    pub fn verify_node_key(&self, candidate: &str) -> bool {
        let current = self.node_key();
        current.len() == candidate.len()
            && bool::from(current.as_bytes().ct_eq(candidate.as_bytes()))
    }

    pub fn rotate_node_key(&self) -> Result<String, KeyError> {
        if self.node_key_managed_by_env {
            return Err(KeyError::NodeKeyManagedByEnv);
        }
        let next = generate_node_key();
        let node_path = self.agents_dir.join("node.key");
        let tmp_path = self.agents_dir.join("node.key.tmp");
        write_secret_file(&tmp_path, next.as_bytes())?;
        fs::rename(&tmp_path, &node_path)?;
        *self.node_key.write().expect("node_key lock") = next.clone();
        Ok(next)
    }
}

/// 按 RFC 2104 计算标准 HMAC-SHA256 原始 32 字节摘要。
fn hmac_sha256_bytes(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let mut h = Sha256::new();
        h.update(key);
        let digest = h.finalize();
        k_block[..32].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&out);
    bytes
}

/// 按 RFC 2104 计算标准 HMAC-SHA256 并输出小写十六进制摘要。
fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    hex::encode(hmac_sha256_bytes(key, msg))
}

fn generate_node_key() -> String {
    let mut b = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

fn write_secret_file(path: &Path, data: &[u8]) -> Result<(), std::io::Error> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_gcm_seal_and_open_roundtrip() {
        let key = [7u8; 32];
        let cipher = SettingsCipher {
            cipher: Aes256Gcm::new_from_slice(&key).unwrap(),
        };
        let sealed = cipher.seal(b"aad-test", b"secret-value").unwrap();
        assert_eq!(sealed.len(), 12 + 12 + 16);
        let plain = cipher.open(b"aad-test", &sealed).unwrap();
        assert_eq!(plain, b"secret-value");
        assert!(cipher.open(b"wrong-aad", &sealed).is_err());
    }
}
