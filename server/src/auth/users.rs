//! Password-only authentication for one administrator. The legacy user ID remains
//! the owner of existing records. No client input selects an identity.
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gh_protocol::{now_unix_ms, sha256_hex};
use rusqlite::{params, OptionalExtension};
use thiserror::Error;
use tokio::sync::Semaphore;

use super::password::{
    check_password, encode_password, random_token, valid_password, LEGACY_PREFIX,
};
use super::throttle::Attempts;
use crate::db::{DbError, SqliteStore};

pub const SESSION_TTL_SECS: i64 = 8 * 3600;
pub const REMEMBER_SESSION_TTL_SECS: i64 = 30 * 24 * 3600;
const REMEMBER_REFRESH_THRESHOLD_MS: i64 = 15 * 24 * 3600 * 1000;
const IDLE_MS: i64 = 15 * 60_000;
pub const RECENT_MS: i64 = 5 * 60_000;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("密码错误。")]
    Credentials,
    #[error("当前密码错误。")]
    CurrentPassword,
    #[error("登录会话已过期。")]
    Session,
    #[error("尝试过于频繁，请在 {0} 秒后重试。")]
    RateLimit(u64),
    #[error(
        "请使用 12–128 位密码，包含大小写英文字母、数字和英文特殊符号，避开常见或已泄露的密码。"
    )]
    PasswordPolicy,
    #[error("当前密码不符合安全要求，请先更新密码。")]
    UpgradeRequired,
    #[error("新密码不能与当前密码相同。")]
    SamePassword,
    #[error("配置错误：{0}")]
    Bootstrap(String),
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

#[derive(Clone)]
pub struct SessionInfo {
    pub user_id: i64,
    pub expires_at_ms: i64,
    pub verified_at: i64,
    pub persistent: bool,
    pub token: String,
}

pub struct AuthService {
    main: SqliteStore,
    attempts: Mutex<Attempts>,
    hash_slots: Arc<Semaphore>,
    blocked: HashSet<String>,
}

impl AuthService {
    pub fn new(main: SqliteStore, blocklist: Option<&std::path::Path>) -> std::io::Result<Self> {
        let mut blocked = HashSet::new();
        if let Some(path) = blocklist {
            use std::io::{BufRead, BufReader};
            for line in BufReader::new(std::fs::File::open(path)?).lines() {
                let digest = line?;
                if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "expected one SHA-256 digest per line",
                    ));
                }
                blocked.insert(digest.to_ascii_lowercase());
            }
        }
        Ok(Self {
            main,
            attempts: Mutex::new(Attempts::default()),
            hash_slots: Arc::new(Semaphore::new(2)),
            blocked,
        })
    }

    fn allowed(&self, password: &str) -> bool {
        valid_password(password) && !self.blocked.contains(&sha256_hex(password.as_bytes()))
    }

    // Keep the permit inside the blocking job even if the request is cancelled.
    async fn hash_job<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, AuthError> {
        let slot = self
            .hash_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| AuthError::RateLimit(2))?;
        Ok(tokio::task::spawn_blocking(move || {
            let _slot = slot;
            work()
        })
        .await
        .map_err(DbError::from)?)
    }

    pub async fn bootstrap(&self, password: &str) -> Result<(), AuthError> {
        let count = self
            .main
            .read(|db| db.query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0)))
            .await?;
        match count {
            0 => (),
            1 => return Ok(()),
            _ => {
                return Err(AuthError::Bootstrap(
                    "检测到多个管理员，已停止启动以避免错误合并身份。".into(),
                ))
            }
        }
        if !self.allowed(password) {
            return Err(AuthError::Bootstrap(format!(
                "首次启动请设置 GH_ADMIN_PASSWORD 或 GH_ADMIN_PASSWORD_FILE。{}",
                AuthError::PasswordPolicy
            )));
        }
        let password = password.to_owned();
        let hash = self.hash_job(move || encode_password(&password)).await?;
        self.main
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO users(username,password_hash,created_at)
                SELECT '',?1,?2 WHERE NOT EXISTS (SELECT 1 FROM users)",
                    params![hash, now_unix_ms()],
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    async fn authenticate(
        &self,
        password: &str,
        ip: &str,
        ua: &str,
    ) -> Result<(i64, String), AuthError> {
        let attempt = self
            .attempts
            .lock()
            .expect("login attempts")
            .reserve(ip, Instant::now())
            .map_err(AuthError::RateLimit)?;
        let (id, hash) = self
            .main
            .read(|db| {
                db.query_row(
                    "SELECT id, password_hash FROM users WHERE (SELECT COUNT(*) FROM users)=1",
                    [],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()
            })
            .await?
            .ok_or(AuthError::Credentials)?;
        let candidate = password.to_owned();
        let stored = hash.clone();
        if password.is_empty()
            || password.len() > 512
            || !self
                .hash_job(move || check_password(&candidate, &stored))
                .await?
        {
            let limited = attempt >= 4;
            if limited {
                tracing::warn!(ip, attempt, "administrator password retries throttled");
            }
            let action = if limited {
                "auth.throttled"
            } else {
                "auth.failed"
            };
            let detail = serde_json::json!({
                "ip": ip, "ua": ua.chars().take(256).collect::<String>(), "attempt": attempt
            })
            .to_string();
            self.main.write(move |tx| {
                tx.execute(
                    "INSERT INTO audit_logs(user_id,action,detail_json,created_at) VALUES(?1,?2,?3,?4)",
                    params![id, action, detail, now_unix_ms()],
                )?;
                Ok(())
            }).await?;
            return Err(AuthError::Credentials);
        }
        self.attempts.lock().expect("login attempts").success(ip);
        Ok((id, hash))
    }

    pub async fn login(
        &self,
        password: &str,
        replacement: Option<&str>,
        remember: bool,
        ip: &str,
        ua: &str,
    ) -> Result<SessionInfo, AuthError> {
        let (id, old) = self.authenticate(password, ip, ua).await?;
        let must_change = !self.allowed(password);
        let new_hash = if must_change {
            let next = replacement.ok_or(AuthError::UpgradeRequired)?;
            if !self.allowed(next) {
                return Err(AuthError::PasswordPolicy);
            }
            let next = next.to_owned();
            Some(self.hash_job(move || encode_password(&next)).await?)
        } else if replacement.is_some() {
            return Err(AuthError::SamePassword);
        } else if old.starts_with(LEGACY_PREFIX) {
            let pw = password.to_owned();
            Some(self.hash_job(move || encode_password(&pw)).await?)
        } else {
            None
        };

        let token = random_token(32);
        let digest = sha256_hex(token.as_bytes());
        let now = now_unix_ms();
        let ttl_secs = if remember {
            REMEMBER_SESSION_TTL_SECS
        } else {
            SESSION_TTL_SECS
        };
        let expires = now + ttl_secs * 1000;
        let persistent = i32::from(remember);
        let ip = ip.to_owned();
        let ua: String = ua.chars().take(256).collect();
        let saved = self
            .main
            .write(move |tx| {
                // Compare again under the writer lock so a concurrent password change wins.
                if tx.execute(
                    "UPDATE users SET last_login_at=?1,password_hash=COALESCE(?2,password_hash)
                WHERE id=?3 AND password_hash=?4",
                    params![now, new_hash, id, old],
                )? == 0
                {
                    return Ok(false);
                }
                if must_change {
                    revoke_after_change(tx, id, now)?;
                }
                tx.execute(
                    "INSERT INTO sessions(id,user_id,expires_at,ip,ua,last_activity,verified_at,persistent)
                        VALUES (?1,?2,?3,?4,?5,?6,?6,?7)",
                    params![digest, id, expires, ip, ua, now, persistent],
                )?;
                tx.execute(
                    "INSERT INTO audit_logs(user_id,action,detail_json,created_at)
                VALUES (?1,'auth.login',json_object('ip',?2,'ua',?3,'remember',?4),?5)",
                    params![id, ip, ua, remember, now],
                )?;
                Ok(true)
            })
            .await?;
        if !saved {
            return Err(AuthError::Credentials);
        }
        Ok(SessionInfo {
            user_id: id,
            expires_at_ms: expires,
            verified_at: now,
            persistent: remember,
            token,
        })
    }

    /// Passive verification, including SSE, WebSocket checks and background refresh, never renews idle time.
    pub async fn verify_session(&self, token: &str) -> Result<SessionInfo, AuthError> {
        if token.len() != 43 {
            return Err(AuthError::Session);
        }
        let digest = sha256_hex(token.as_bytes());
        let row = self
            .main
            .read(move |db| {
                let now = now_unix_ms();
                db.query_row(
                    "SELECT user_id,expires_at,verified_at,persistent FROM sessions
                WHERE id=?1 AND expires_at>?2 AND (persistent=1 OR last_activity>?3)",
                    params![digest, now, now - IDLE_MS],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)),
                )
                .optional()
            })
            .await?;
        let (user_id, expires_at_ms, verified_at, persistent) = row.ok_or(AuthError::Session)?;
        Ok(SessionInfo {
            user_id,
            expires_at_ms,
            verified_at,
            persistent,
            token: token.to_owned(),
        })
    }

    /// Record real user activity. For persistent sessions nearing the halfway mark,
    /// slides `expires_at` forward and returns `Ok(true)` so the caller can refresh `Set-Cookie`.
    pub async fn activity(&self, session: &SessionInfo) -> Result<bool, AuthError> {
        let digest = sha256_hex(session.token.as_bytes());
        let extended = self
            .main
            .write(move |tx| {
                let now = now_unix_ms();
                let current: Option<(i64, i64)> = tx
                    .query_row(
                        "SELECT persistent, expires_at FROM sessions
                     WHERE id=?1 AND expires_at>?2 AND (persistent=1 OR last_activity>?3)",
                        params![digest, now, now - IDLE_MS],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((persistent, expires_at)) = current else {
                    return Ok(None);
                };
                let should_extend =
                    persistent == 1 && expires_at < now + REMEMBER_REFRESH_THRESHOLD_MS;
                let new_expires = if should_extend {
                    now + REMEMBER_SESSION_TTL_SECS * 1000
                } else {
                    expires_at
                };
                tx.execute(
                    "UPDATE sessions SET last_activity=?1, expires_at=?2 WHERE id=?3",
                    params![now, new_expires, digest],
                )?;
                Ok(Some(should_extend))
            })
            .await?;
        extended.ok_or(AuthError::Session)
    }

    pub async fn expire_sessions(&self) -> Result<(), AuthError> {
        self.main
            .write(|tx| {
                let now = now_unix_ms();
                tx.execute(
                    "INSERT INTO audit_logs(user_id,action,detail_json,created_at)
                SELECT user_id,'auth.expired',json_object('ip',ip),?1 FROM sessions
                WHERE expires_at<=?1 OR (persistent=0 AND last_activity<=?2)",
                    params![now, now - IDLE_MS],
                )?;
                tx.execute(
                    "DELETE FROM sessions WHERE expires_at<=?1 OR (persistent=0 AND last_activity<=?2)",
                    params![now, now - IDLE_MS],
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn logout(&self, session: &SessionInfo) -> Result<(), AuthError> {
        let digest = sha256_hex(session.token.as_bytes());
        self.main
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO audit_logs(user_id,action,detail_json,created_at)
                SELECT user_id,'auth.logout',json_object('ip',ip),?1 FROM sessions WHERE id=?2",
                    params![now_unix_ms(), digest],
                )?;
                tx.execute("DELETE FROM sessions WHERE id=?1", [digest])?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub async fn confirm_password(
        &self,
        session: &SessionInfo,
        current: &str,
        replacement: Option<&str>,
        ip: &str,
        ua: &str,
    ) -> Result<(), AuthError> {
        let (id, old) = self
            .authenticate(current, ip, ua)
            .await
            .map_err(|e| match e {
                AuthError::Credentials => AuthError::CurrentPassword,
                other => other,
            })?;
        if id != session.user_id {
            return Err(AuthError::Session);
        }
        let new_hash = if let Some(next) = replacement {
            if !self.allowed(next) {
                return Err(AuthError::PasswordPolicy);
            }
            if current == next {
                return Err(AuthError::SamePassword);
            }
            let next = next.to_owned();
            Some(self.hash_job(move || encode_password(&next)).await?)
        } else {
            None
        };
        let digest = sha256_hex(session.token.as_bytes());
        let ip = ip.to_owned();
        let updated = self
            .main
            .write(move |tx| {
                let now = now_unix_ms();
                let live = tx.execute(
                    "UPDATE sessions SET verified_at=?1,last_activity=?1
                 WHERE id=?2 AND user_id=?3 AND expires_at>?1 AND (persistent=1 OR last_activity>?4)
                 AND EXISTS(SELECT 1 FROM users WHERE id=?3 AND password_hash=?5)",
                    params![now, digest, id, now - IDLE_MS, old],
                )?;
                if live == 0 {
                    return Ok(false);
                }
                if let Some(hash) = new_hash {
                    tx.execute(
                        "UPDATE users SET password_hash=?1 WHERE id=?2",
                        params![hash, id],
                    )?;
                    revoke_after_change(tx, id, now)?;
                } else {
                    tx.execute(
                        "INSERT INTO audit_logs(user_id,action,detail_json,created_at)
                     VALUES(?1,'auth.reauthenticated',json_object('ip',?2),?3)",
                        params![id, ip, now],
                    )?;
                }
                Ok(true)
            })
            .await?;
        if !updated {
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

    pub async fn issue_mcp_token(&self, session: &SessionInfo) -> Result<(i64, String), AuthError> {
        let user_id = session.user_id;
        let digest = sha256_hex(session.token.as_bytes());
        let raw_token = random_token(32);
        let token_hash = sha256_hex(raw_token.as_bytes());
        let now = now_unix_ms();
        let issued = self.main
            .write(move |tx| {
                let live = tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND user_id=?2
                    AND expires_at>?3 AND (persistent=1 OR last_activity>?4) AND verified_at>?5)",
                    params![digest,user_id,now,now-IDLE_MS,now-RECENT_MS], |r|r.get::<_,bool>(0))?;
                if !live { return Ok(false); }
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
                Ok(true)
            })
            .await?;
        if !issued {
            return Err(AuthError::Session);
        }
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
}

fn revoke_after_change(tx: &rusqlite::Transaction<'_>, id: i64, now: i64) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM sessions WHERE user_id=?1", [id])?;
    tx.execute("DELETE FROM mcp_credentials WHERE user_id=?1", [id])?;
    tx.execute(
        "INSERT INTO audit_logs(user_id,action,created_at) VALUES(?1,'auth.password_change',?2)",
        params![id, now],
    )?;
    Ok(())
}
