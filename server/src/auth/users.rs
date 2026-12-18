//! User authentication, Argon2id password verification (Go-compatible), session lifecycle,
//! rate limiting, and MCP Bearer token management.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use base64::Engine;
use gh_protocol::{now_unix_ms, sha256_hex};
use rand::RngCore;
use rusqlite::{params, OptionalExtension};
use subtle::ConstantTimeEq;
use thiserror::Error;

use crate::db::{DbError, SqliteStore};

pub const SESSION_TTL_SECS: i64 = 24 * 3600;
const HASH_PREFIX: &str = "$argon2id$v=19$m=19456,t=2,p=1$";

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("用户名或密码错误。")]
    Credentials,
    #[error("登录会话已过期。")]
    Session,
    #[error("登录尝试过于频繁，请稍后再试。")]
    RateLimit,
    #[error("新密码长度须为 12–256 个字符。")]
    PasswordPolicy,
    #[error("新密码不能与当前密码相同。")]
    SamePassword,
    #[error("配置错误：{0}")]
    Bootstrap(String),
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub user_id: i64,
    pub username: String,
    pub expires_at_ms: i64,
    pub token: String,
}

struct RateEntry {
    until: Instant,
    count: u32,
}

pub struct AuthService {
    main: SqliteStore,
    attempts: Mutex<HashMap<String, RateEntry>>,
}

impl AuthService {
    pub fn new(main: SqliteStore) -> Self {
        Self {
            main,
            attempts: Mutex::new(HashMap::new()),
        }
    }

    /// Create initial administrator once if `users` is empty (mirrors Go `auth.Bootstrap`).
    pub async fn bootstrap(
        &self,
        username: &str,
        password: &str,
        allow_generate_local: bool,
    ) -> Result<Option<String>, AuthError> {
        let exists: bool = self
            .main
            .read(|conn| {
                conn.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get::<_, i64>(0))
                    .map(|v| v != 0)
            })
            .await?;
        if exists {
            return Ok(None);
        }
        let user_chars = username.chars().count();
        if user_chars == 0 || user_chars > 64 {
            return Err(AuthError::Bootstrap(
                "GH_ADMIN_USER must be 1–64 characters".into(),
            ));
        }
        let mut generated = None;
        let effective_password = if password.is_empty() && allow_generate_local {
            let pwd = random_token(24);
            generated = Some(pwd.clone());
            pwd
        } else {
            password.to_owned()
        };
        if !valid_password(&effective_password) {
            return Err(AuthError::Bootstrap(
                "GH_ADMIN_PASSWORD must be at least 12 characters and at most 256 bytes".into(),
            ));
        }

        let stored = encode_password(&effective_password);
        let uname = username.to_owned();
        let now = now_unix_ms();
        self.main
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO users(username, password_hash, created_at)
                     SELECT ?1, ?2, ?3 WHERE NOT EXISTS (SELECT 1 FROM users)",
                    params![uname, stored, now],
                )?;
                Ok(())
            })
            .await?;
        Ok(generated)
    }

    pub async fn login(
        &self,
        username: &str,
        password: &str,
        ip: &str,
        user_agent: &str,
    ) -> Result<SessionInfo, AuthError> {
        if !self.allow_attempt(ip) {
            return Err(AuthError::RateLimit);
        }

        let uname = username.to_owned();
        let row: Option<(i64, String, String)> = self
            .main
            .read(move |conn| {
                conn.query_row(
                    "SELECT id, username, password_hash FROM users WHERE username = ?1",
                    params![uname],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
            })
            .await?;

        let (user_id, db_username, stored_hash) = match row {
            Some(r) => r,
            None => {
                // Run dummy hash for timing resistance.
                let _ = check_password(password, "");
                return Err(AuthError::Credentials);
            }
        };

        if !check_password(password, &stored_hash) {
            return Err(AuthError::Credentials);
        }

        let token = random_token(32);
        let token_digest = sha256_hex(token.as_bytes());
        let now = now_unix_ms();
        let expires_at = now + SESSION_TTL_SECS * 1000;
        let ip_owned = ip.to_owned();
        let ua_owned = user_agent.chars().take(512).collect::<String>();

        self.main
            .write(move |tx| {
                tx.execute("DELETE FROM sessions WHERE expires_at <= ?1", params![now])?;
                tx.execute(
                    "INSERT INTO sessions(id, user_id, expires_at, ip, ua) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![token_digest, user_id, expires_at, ip_owned, ua_owned],
                )?;
                tx.execute(
                    "UPDATE users SET last_login_at = ?1 WHERE id = ?2",
                    params![now, user_id],
                )?;
                tx.execute(
                    "INSERT INTO audit_logs(user_id, action, created_at) VALUES (?1, 'auth.login', ?2)",
                    params![user_id, now],
                )?;
                Ok(())
            })
            .await?;

        self.release_attempt(ip);
        Ok(SessionInfo {
            user_id,
            username: db_username,
            expires_at_ms: expires_at,
            token,
        })
    }

    pub async fn verify_session(&self, token: &str) -> Result<SessionInfo, AuthError> {
        if token.len() != 43 {
            return Err(AuthError::Session);
        }
        let token_digest = sha256_hex(token.as_bytes());
        let now = now_unix_ms();
        let row: Option<(i64, String, i64)> = self
            .main
            .read(move |conn| {
                conn.query_row(
                    "SELECT u.id, u.username, s.expires_at
                     FROM sessions s JOIN users u ON u.id = s.user_id
                     WHERE s.id = ?1 AND s.expires_at > ?2",
                    params![token_digest, now],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
            })
            .await?;

        let Some((user_id, username, expires_at_ms)) = row else {
            return Err(AuthError::Session);
        };
        Ok(SessionInfo {
            user_id,
            username,
            expires_at_ms,
            token: token.to_owned(),
        })
    }

    pub async fn logout(&self, session: &SessionInfo) -> Result<(), AuthError> {
        let token_digest = sha256_hex(session.token.as_bytes());
        let user_id = session.user_id;
        let now = now_unix_ms();
        self.main
            .write(move |tx| {
                let deleted = tx.execute("DELETE FROM sessions WHERE id = ?1", params![token_digest])?;
                if deleted > 0 {
                    tx.execute(
                        "INSERT INTO audit_logs(user_id, action, created_at) VALUES (?1, 'auth.logout', ?2)",
                        params![user_id, now],
                    )?;
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn change_password(
        &self,
        session: &SessionInfo,
        current: &str,
        new_password: &str,
    ) -> Result<(), AuthError> {
        if !valid_password(new_password) {
            return Err(AuthError::PasswordPolicy);
        }
        let limit_key = format!("password:{}", session.user_id);
        if !self.allow_attempt(&limit_key) {
            return Err(AuthError::RateLimit);
        }

        let user_id = session.user_id;
        let stored: Option<String> = self
            .main
            .read(move |conn| {
                conn.query_row(
                    "SELECT password_hash FROM users WHERE id = ?1",
                    params![user_id],
                    |r| r.get(0),
                )
                .optional()
            })
            .await?;
        let Some(stored_hash) = stored else {
            return Err(AuthError::Session);
        };
        if current.is_empty() || current.len() > 256 || !check_password(current, &stored_hash) {
            return Err(AuthError::Credentials);
        }
        if current == new_password {
            self.release_attempt(&limit_key);
            return Err(AuthError::SamePassword);
        }

        let new_hash = encode_password(new_password);
        let token_digest = sha256_hex(session.token.as_bytes());
        let now = now_unix_ms();

        let updated = self
            .main
            .write(move |tx| {
                let count = tx.execute(
                    "UPDATE users SET password_hash = ?1 WHERE id = ?2 AND password_hash = ?3
                     AND EXISTS (SELECT 1 FROM sessions WHERE id = ?4 AND user_id = users.id AND expires_at > ?5)",
                    params![new_hash, user_id, stored_hash, token_digest, now],
                )?;
                if count > 0 {
                    tx.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?;
                    tx.execute("DELETE FROM mcp_credentials WHERE user_id = ?1", params![user_id])?;
                    tx.execute(
                        "INSERT INTO audit_logs(user_id, action, created_at) VALUES (?1, 'auth.password_change', ?2)",
                        params![user_id, now],
                    )?;
                }
                Ok(count)
            })
            .await?;

        self.release_attempt(&limit_key);
        if updated == 0 {
            return Err(AuthError::Session);
        }
        Ok(())
    }

    pub async fn mcp_token_created_at(&self, user_id: i64) -> Result<i64, AuthError> {
        let created: Option<i64> = self
            .main
            .read(move |conn| {
                conn.query_row(
                    "SELECT created_at FROM mcp_credentials WHERE user_id = ?1",
                    params![user_id],
                    |r| r.get(0),
                )
                .optional()
            })
            .await?;
        Ok(created.unwrap_or(0))
    }

    pub async fn issue_mcp_token(&self, user_id: i64) -> Result<(i64, String), AuthError> {
        let raw_token = random_token(32);
        let token_hash = sha256_hex(raw_token.as_bytes());
        let now = now_unix_ms();
        self.main
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO mcp_credentials(user_id, token_hash, created_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(user_id) DO UPDATE SET token_hash = excluded.token_hash, created_at = excluded.created_at",
                    params![user_id, token_hash, now],
                )?;
                tx.execute(
                    "INSERT INTO audit_logs(user_id, action, created_at) VALUES (?1, 'mcp.token_issue', ?2)",
                    params![user_id, now],
                )?;
                Ok(())
            })
            .await?;
        Ok((now, raw_token))
    }

    pub async fn revoke_mcp_token(&self, user_id: i64) -> Result<(), AuthError> {
        let now = now_unix_ms();
        self.main
            .write(move |tx| {
                tx.execute("DELETE FROM mcp_credentials WHERE user_id = ?1", params![user_id])?;
                tx.execute(
                    "INSERT INTO audit_logs(user_id, action, created_at) VALUES (?1, 'mcp.token_revoke', ?2)",
                    params![user_id, now],
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn verify_mcp_bearer(&self, bearer: &str) -> Result<i64, AuthError> {
        if bearer.len() != 43 {
            return Err(AuthError::Session);
        }
        let digest = sha256_hex(bearer.as_bytes());
        let uid: Option<i64> = self
            .main
            .read(move |conn| {
                conn.query_row(
                    "SELECT user_id FROM mcp_credentials WHERE token_hash = ?1",
                    params![digest],
                    |r| r.get(0),
                )
                .optional()
            })
            .await?;
        uid.ok_or(AuthError::Session)
    }

    fn allow_attempt(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut map = self.attempts.lock().expect("attempts lock");
        map.retain(|_, v| v.until > now);
        let entry = map.entry(key.to_owned()).or_insert(RateEntry {
            until: now + Duration::from_secs(60),
            count: 0,
        });
        if entry.count >= 5 {
            return false;
        }
        entry.count += 1;
        true
    }

    fn release_attempt(&self, key: &str) {
        let mut map = self.attempts.lock().expect("attempts lock");
        if let Some(entry) = map.get_mut(key) {
            if entry.count <= 1 {
                map.remove(key);
            } else {
                entry.count -= 1;
            }
        }
    }
}

pub fn valid_password(password: &str) -> bool {
    password.chars().count() >= 12 && password.len() <= 256
}

pub fn encode_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let key = argon2id_key(password, &salt);
    format!(
        "{HASH_PREFIX}{}${}",
        STANDARD_NO_PAD.encode(salt),
        STANDARD_NO_PAD.encode(key)
    )
}

pub fn check_password(password: &str, stored: &str) -> bool {
    let mut salt = [0u8; 16];
    let mut expected = [0u8; 32];
    let mut valid = false;

    if let Some(rest) = stored.strip_prefix(HASH_PREFIX) {
        if let Some((salt_part, hash_part)) = rest.split_once('$') {
            if let (Ok(ds), Ok(dh)) = (
                STANDARD_NO_PAD.decode(salt_part),
                STANDARD_NO_PAD.decode(hash_part),
            ) {
                if ds.len() == 16 && dh.len() == 32 {
                    salt.copy_from_slice(&ds);
                    expected.copy_from_slice(&dh);
                    valid = true;
                }
            }
        }
    }

    let computed = argon2id_key(password, &salt);
    let matches = bool::from(computed.ct_eq(&expected));
    valid && matches
}

fn argon2id_key(password: &str, salt: &[u8; 16]) -> [u8; 32] {
    let params = Params::new(19_456, 2, 1, Some(32)).expect("valid argon2id params");
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; 32];
    argon
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .expect("argon2id hashing");
    out
}

pub fn random_token(num_bytes: usize) -> String {
    let mut b = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon2id_format_matches_go_prefix_and_verifies() {
        let encoded = encode_password("super-secure-pass-123");
        assert!(encoded.starts_with(HASH_PREFIX));
        assert!(check_password("super-secure-pass-123", &encoded));
        assert!(!check_password("wrong-password-12345", &encoded));
    }
}
