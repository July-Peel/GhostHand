//! Strict PRAGMA user_version + sqlite_master structural migration engine (Stage 3 §3.1).

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use thiserror::Error;

use crate::db::legacy::{
    LEGACY_MAIN_MIGRATIONS, LEGACY_V15_TABLES, MAIN_LEGACY_VERSION, MAIN_TARGET_VERSION,
    MAIN_V16_MIGRATION, MAIN_V16_NEW_TABLES, METRICS_TARGET_VERSION, METRICS_V1_MIGRATION,
    METRICS_V1_TABLES,
};

#[derive(Debug, Error)]
pub enum MigrateError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("migration lock is held by another controller instance: {0}")]
    LockBusy(String),
    #[error("unexpected journal mode `{0}`, expected `wal`")]
    InvalidJournalMode(String),
    #[error("database schema version {0} is unsupported (expected 0, 15, or 16)")]
    UnsupportedMainVersion(i32),
    #[error("legacy schema version {0} (< 15) must first be upgraded to v15 on a backup before migrating to 2.0")]
    LegacyVersionNeedsV15First(i32),
    #[error("metrics database schema version {0} is unsupported (expected 0 or 1)")]
    UnsupportedMetricsVersion(i32),
    #[error("database user_version is 0 but business tables already exist: {0:?}")]
    DirtyVersionZero(Vec<String>),
    #[error("database schema structure verification failed; missing tables: {0:?}")]
    MissingTables(Vec<String>),
    #[error("database schema structure verification failed; missing columns: {0:?}")]
    MissingColumns(Vec<String>),
    #[error("foreign key integrity check failed with {0} violation(s)")]
    ForeignKeyViolations(usize),
}

/// Advisory single-instance migration lock file removed automatically on drop.
pub struct MigrationLock {
    path: PathBuf,
}

impl MigrationLock {
    pub fn acquire(data_dir: &Path) -> Result<Self, MigrateError> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join(".migrate.lock");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    MigrateError::LockBusy(path.display().to_string())
                } else {
                    MigrateError::Io(e)
                }
            })?;
        Ok(Self { path })
    }
}

impl Drop for MigrationLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub fn configure_connection(conn: &Connection) -> Result<(), MigrateError> {
    conn.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;")?;
    Ok(())
}

pub fn enable_wal(conn: &Connection) -> Result<(), MigrateError> {
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL;", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(MigrateError::InvalidJournalMode(mode));
    }
    Ok(())
}

pub fn list_user_tables(conn: &Connection) -> Result<BTreeSet<String>, MigrateError> {
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut set = BTreeSet::new();
    for row in rows {
        set.insert(row?);
    }
    Ok(set)
}

fn check_foreign_keys(conn: &Connection) -> Result<(), MigrateError> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check;")?;
    let count = stmt.query_map([], |_| Ok(()))?.count();
    if count > 0 {
        return Err(MigrateError::ForeignKeyViolations(count));
    }
    Ok(())
}

/// 校验核心表必须包含的关键列，避免同名缺列表被误判为有效结构（D2 修复）。
pub fn verify_critical_columns(conn: &Connection) -> Result<(), MigrateError> {
    const CHECKS: &[(&str, &[&str])] = &[
        ("devices", &["id", "machine_id", "conn_gen", "agent_ack", "controller_ack", "auto_approve"]),
        ("device_credentials", &["device_id", "token_hash", "pending_hash", "revoked_at"]),
        ("device_ssh_credentials", &["device_id", "secret_ciphertext", "host_agent_id", "enabled"]),
        ("device_probe_config", &["device_id", "enabled", "host_enabled", "period_ms", "revision", "applied_revision"]),
        ("probe_targets", &["target_id", "device_id", "host", "port", "family", "interval_ms", "timeout_ms", "retired_at"]),
        ("music_requests", &["request_id", "user_id", "device_id", "idempotency_key", "request_hash", "state"]),
    ];
    let mut missing = Vec::new();
    for (table, cols) in CHECKS {
        let pragma = format!("PRAGMA table_info(\"{table}\");");
        let mut stmt = conn.prepare(&pragma)?;
        let actual: BTreeSet<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(Result::ok)
            .collect();
        for col in *cols {
            if !actual.contains(*col) {
                missing.push(format!("{table}.{col}"));
            }
        }
    }
    if !missing.is_empty() {
        return Err(MigrateError::MissingColumns(missing));
    }
    Ok(())
}

fn verify_expected_tables(conn: &Connection, expected: &[&str]) -> Result<(), MigrateError> {
    let actual = list_user_tables(conn)?;
    let missing: Vec<String> = expected
        .iter()
        .filter(|name| !actual.contains(**name))
        .map(|s| (*s).to_owned())
        .collect();
    if !missing.is_empty() {
        return Err(MigrateError::MissingTables(missing));
    }
    Ok(())
}

/// Migrate `ghosthand.db` from v0 (fresh) or v15 (legacy Go) to v16, or verify existing v16.
pub fn migrate_main_db(conn: &mut Connection) -> Result<i32, MigrateError> {
    enable_wal(conn)?;
    configure_connection(conn)?;

    let tx = conn.transaction()?;
    let version: i32 = tx.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
    let existing_tables = list_user_tables(&tx)?;

    match version {
        0 => {
            if !existing_tables.is_empty() {
                return Err(MigrateError::DirtyVersionZero(
                    existing_tables.into_iter().collect(),
                ));
            }
            for (_name, step_ver, sql) in LEGACY_MAIN_MIGRATIONS {
                tx.execute_batch(sql)?;
                if *step_ver > 1 {
                    tx.execute_batch(&format!("PRAGMA user_version = {step_ver};"))?;
                }
            }
            verify_expected_tables(&tx, LEGACY_V15_TABLES)?;
            tx.execute_batch(MAIN_V16_MIGRATION)?;
        }
        1..=14 => {
            return Err(MigrateError::LegacyVersionNeedsV15First(version));
        }
        v if v == MAIN_LEGACY_VERSION => {
            // Existing Go v15 database: verify all 30 legacy tables, then apply ONLY 016.
            verify_expected_tables(&tx, LEGACY_V15_TABLES)?;
            tx.execute_batch(MAIN_V16_MIGRATION)?;
        }
        v if v == MAIN_TARGET_VERSION => {
            // Re-verify full 34-table structure even when user_version is already 16.
        }
        other => {
            return Err(MigrateError::UnsupportedMainVersion(other));
        }
    }

    let mut all_v16_tables: Vec<&str> = Vec::with_capacity(34);
    all_v16_tables.extend_from_slice(LEGACY_V15_TABLES);
    all_v16_tables.extend_from_slice(MAIN_V16_NEW_TABLES);
    verify_expected_tables(&tx, &all_v16_tables)?;
    verify_critical_columns(&tx)?;
    check_foreign_keys(&tx)?;
    tx.commit()?;
    Ok(MAIN_TARGET_VERSION)
}

/// Migrate `metrics.db` from v0 to v1, or verify existing v1 (4 tables).
pub fn migrate_metrics_db(conn: &mut Connection) -> Result<i32, MigrateError> {
    enable_wal(conn)?;
    configure_connection(conn)?;

    let tx = conn.transaction()?;
    let version: i32 = tx.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
    let existing_tables = list_user_tables(&tx)?;

    match version {
        0 => {
            if !existing_tables.is_empty() {
                return Err(MigrateError::DirtyVersionZero(
                    existing_tables.into_iter().collect(),
                ));
            }
            tx.execute_batch(METRICS_V1_MIGRATION)?;
        }
        v if v == METRICS_TARGET_VERSION => {}
        other => {
            return Err(MigrateError::UnsupportedMetricsVersion(other));
        }
    }

    verify_expected_tables(&tx, METRICS_V1_TABLES)?;
    tx.commit()?;
    Ok(METRICS_TARGET_VERSION)
}
