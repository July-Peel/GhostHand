//! Strict PRAGMA user_version + sqlite_master structural migration engine (Stage 3 §3.1).

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use thiserror::Error;

use crate::db::legacy::{
    LEGACY_MAIN_MIGRATIONS, LEGACY_V15_TABLES, MAIN_LEGACY_VERSION, MAIN_TARGET_VERSION,
    MAIN_V16_MIGRATION, MAIN_V16_NEW_TABLES, MAIN_V17_MIGRATION, MAIN_V18_MIGRATION,
    MAIN_V18_NEW_TABLES, MAIN_V19_MIGRATION, MAIN_V20_MIGRATION, MAIN_V21_MIGRATION,
    MAIN_V22_MIGRATION, MAIN_V23_MIGRATION, MAIN_V23_NEW_TABLES, METRICS_TARGET_VERSION,
    METRICS_V1_MIGRATION, METRICS_V1_TABLES, METRICS_V2_MIGRATION, METRICS_V2_NEW_TABLES,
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
    #[error("database schema version {0} is unsupported (expected 0 or 15..=23)")]
    UnsupportedMainVersion(i32),
    #[error("legacy schema version {0} (< 15) must first be upgraded to v15 on a backup before migrating to 2.0")]
    LegacyVersionNeedsV15First(i32),
    #[error("metrics database schema version {0} is unsupported (expected 0..=2)")]
    UnsupportedMetricsVersion(i32),
    #[error("database user_version is 0 but business tables already exist: {0:?}")]
    DirtyVersionZero(Vec<String>),
    #[error("database schema structure verification failed; missing tables: {0:?}")]
    MissingTables(Vec<String>),
    #[error("database schema structure verification failed; missing columns: {0:?}")]
    MissingColumns(Vec<String>),
    #[error("schema does not match the migration manifest: {0:?}")]
    SchemaMismatch(Vec<String>),
    #[error("database integrity check failed")]
    Integrity,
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
    let mut count = 0;
    let mut rows = stmt.query([])?;
    while rows.next()?.is_some() { count += 1; }
    if count > 0 {
        return Err(MigrateError::ForeignKeyViolations(count));
    }
    Ok(())
}

/// Build the reference in memory only. Compare metadata rather than raw CREATE TABLE
/// text so whitespace and SQLite's ALTER TABLE formatting do not affect upgrades.
fn verify_manifest(conn: &Connection, scripts: &[&str]) -> Result<(), MigrateError> {
    let reference = Connection::open_in_memory()?;
    for script in scripts {
        reference.execute_batch(script)?;
    }
    fn objects(db: &Connection) -> rusqlite::Result<BTreeSet<String>> {
        let mut stmt = db.prepare(
            r#"SELECT printf('column %s.%s %s %d %d', m.name, c.name, upper(c.type), c."notnull", c.pk)
                 FROM sqlite_master m JOIN pragma_table_info(m.name) c WHERE m.type='table'
               UNION ALL
               SELECT printf('foreign key %s.%s -> %s.%s %s %s', m.name, f."from", f."table", f."to", f.on_update, f.on_delete)
                 FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) f WHERE m.type='table'
               UNION ALL
               SELECT printf('index %s.%s %d %d %d %s %d', m.name,
                        CASE WHEN i.origin='c' THEN i.name ELSE i.origin END,
                        i."unique", i.partial, x.seqno, x.name, x."desc")
                 FROM sqlite_master m JOIN pragma_index_list(m.name) i JOIN pragma_index_xinfo(i.name) x
                WHERE m.type='table' AND x."key"=1
               UNION ALL
               SELECT 'trigger ' || name FROM sqlite_master WHERE type='trigger'"#,
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect()
    }
    let expected = objects(&reference)?;
    let actual = objects(conn)?;
    let missing: Vec<_> = expected.difference(&actual).cloned().collect();
    if !missing.is_empty() {
        return Err(MigrateError::SchemaMismatch(missing));
    }
    Ok(())
}

pub fn verify_main_schema(conn: &Connection, version: i32) -> Result<(), MigrateError> {
    if !(MAIN_LEGACY_VERSION..=MAIN_TARGET_VERSION).contains(&version) {
        return Err(MigrateError::UnsupportedMainVersion(version));
    }
    verify_expected_tables(conn, LEGACY_V15_TABLES)?;
    let mut scripts: Vec<_> = LEGACY_MAIN_MIGRATIONS.iter().map(|step| step.2).collect();
    if version >= 16 {
        verify_expected_tables(conn, MAIN_V16_NEW_TABLES)?;
        scripts.push(MAIN_V16_MIGRATION);
    }
    if version >= 17 {
        scripts.push(MAIN_V17_MIGRATION);
    }
    if version >= 18 {
        verify_expected_tables(conn, MAIN_V18_NEW_TABLES)?;
        scripts.push(MAIN_V18_MIGRATION);
    }
    if version >= 19 {
        scripts.push(MAIN_V19_MIGRATION);
    }
    if version >= 20 {
        scripts.push(MAIN_V20_MIGRATION);
    }
    if version >= 21 {
        scripts.push(MAIN_V21_MIGRATION);
    }
    if version >= 22 {
        scripts.push(MAIN_V22_MIGRATION);
    }
    if version >= 23 {
        verify_expected_tables(conn, MAIN_V23_NEW_TABLES)?;
        scripts.push(MAIN_V23_MIGRATION);
    }
    verify_manifest(conn, &scripts)
}

pub fn verify_critical_columns(conn: &Connection) -> Result<(), MigrateError> {
    verify_main_schema(conn, MAIN_TARGET_VERSION)
}

fn verify_metrics_schema_at(conn: &Connection, version: i32) -> Result<(), MigrateError> {
    if !(1..=METRICS_TARGET_VERSION).contains(&version) {
        return Err(MigrateError::UnsupportedMetricsVersion(version));
    }
    verify_expected_tables(conn, METRICS_V1_TABLES)?;
    let mut scripts = vec![METRICS_V1_MIGRATION];
    if version >= 2 {
        verify_expected_tables(conn, METRICS_V2_NEW_TABLES)?;
        scripts.push(METRICS_V2_MIGRATION);
    }
    verify_manifest(conn, &scripts)
}

pub fn verify_metrics_schema(conn: &Connection) -> Result<(), MigrateError> {
    let version = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != METRICS_TARGET_VERSION {
        return Err(MigrateError::UnsupportedMetricsVersion(version));
    }
    verify_metrics_schema_at(conn, version)
}

pub fn check_integrity(conn: &Connection) -> Result<(), MigrateError> {
    if conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? != "ok" {
        return Err(MigrateError::Integrity);
    }
    check_foreign_keys(conn)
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

/// Apply missing migrations in order to a fresh or supported existing database.
pub fn migrate_main_db(conn: &mut Connection) -> Result<i32, MigrateError> {
    configure_connection(conn)?;
    let initial: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    match initial {
        0 => {
            let tables = list_user_tables(conn)?;
            if !tables.is_empty() { return Err(MigrateError::DirtyVersionZero(tables.into_iter().collect())); }
        }
        1..=14 => return Err(MigrateError::LegacyVersionNeedsV15First(initial)),
        MAIN_LEGACY_VERSION..=MAIN_TARGET_VERSION => verify_main_schema(conn, initial)?,
        _ => return Err(MigrateError::UnsupportedMainVersion(initial)),
    }
    enable_wal(conn)?;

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
        }
        1..=14 => {
            return Err(MigrateError::LegacyVersionNeedsV15First(version));
        }
        MAIN_LEGACY_VERSION..=MAIN_TARGET_VERSION => {}
        other => {
            return Err(MigrateError::UnsupportedMainVersion(other));
        }
    }

    if version < 16 {
        verify_expected_tables(&tx, LEGACY_V15_TABLES)?;
        tx.execute_batch(MAIN_V16_MIGRATION)?;
    }
    if version < 17 {
        tx.execute_batch(MAIN_V17_MIGRATION)?;
    }
    if version < 18 {
        tx.execute_batch(MAIN_V18_MIGRATION)?;
    }
    if version < 19 {
        tx.execute_batch(MAIN_V19_MIGRATION)?;
    }
    if version < 20 {
        tx.execute_batch(MAIN_V20_MIGRATION)?;
    }
    if version < 21 {
        if tx.query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0))? > 1 {
            return Err(MigrateError::SchemaMismatch(vec!["single administrator required; multiple users found".into()]));
        }
        tx.execute_batch(MAIN_V21_MIGRATION)?;
    }
    if version < 22 {
        tx.execute_batch(MAIN_V22_MIGRATION)?;
    }
    if version < 23 {
        tx.execute_batch(MAIN_V23_MIGRATION)?;
    }
    verify_critical_columns(&tx)?;
    check_foreign_keys(&tx)?;
    tx.commit()?;
    Ok(MAIN_TARGET_VERSION)
}

/// Migrate `metrics.db` from v0/v1 to v2, or verify existing v2 (5 tables).
pub fn migrate_metrics_db(conn: &mut Connection) -> Result<i32, MigrateError> {
    configure_connection(conn)?;
    let initial: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    match initial {
        0 => {
            let tables = list_user_tables(conn)?;
            if !tables.is_empty() { return Err(MigrateError::DirtyVersionZero(tables.into_iter().collect())); }
        }
        1..=METRICS_TARGET_VERSION => verify_metrics_schema_at(conn, initial)?,
        _ => return Err(MigrateError::UnsupportedMetricsVersion(initial)),
    }
    enable_wal(conn)?;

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
        1..=METRICS_TARGET_VERSION => {}
        other => {
            return Err(MigrateError::UnsupportedMetricsVersion(other));
        }
    }

    if version < 2 {
        tx.execute_batch(METRICS_V2_MIGRATION)?;
    }

    verify_metrics_schema(&tx)?;
    tx.commit()?;
    Ok(METRICS_TARGET_VERSION)
}
