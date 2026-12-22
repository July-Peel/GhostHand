//! Hot SQLite backups via `VACUUM INTO` (safe while WAL writers are active).

use std::path::{Path, PathBuf};

use crate::db::open::{DbError, SqliteStore};

pub async fn backup_sqlite(store: &SqliteStore, dest_path: &Path) -> Result<(), DbError> {
    let dest = dest_path.to_string_lossy().into_owned();
    store
        .exec_maintenance(move |conn| {
            conn.execute("VACUUM INTO ?1", [dest])?;
            Ok(())
        })
        .await
}

/// Take a consistent snapshot including committed WAL pages before a schema upgrade.
pub(super) fn backup_before_upgrade(
    conn: &rusqlite::Connection,
    data_dir: &Path,
) -> Result<(), DbError> {
    use crate::db::{check_integrity, verify_main_schema, MAIN_LEGACY_VERSION, MAIN_TARGET_VERSION};
    let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if !(MAIN_LEGACY_VERSION..MAIN_TARGET_VERSION).contains(&version) {
        return Ok(());
    }
    verify_main_schema(conn, version)?;
    check_integrity(conn)?;
    let dest = data_dir.join(format!("ghosthand-v{version}-{}.db", gh_protocol::new_id()));
    let staging =
        SnapshotFile::reserve(&dest.with_extension("tmp")).map_err(crate::db::MigrateError::Io)?;
    conn.execute("VACUUM INTO ?1", [staging.0.to_string_lossy().as_ref()])?;
    let backup = rusqlite::Connection::open_with_flags(
        &staging.0,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let copied = backup.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if copied != version {
        return Err(crate::db::MigrateError::UnsupportedMainVersion(copied).into());
    }
    verify_main_schema(&backup, copied)?;
    check_integrity(&backup)?;
    drop(backup);
    staging
        .publish(&dest)
        .map_err(crate::db::MigrateError::Io)?;
    tracing::info!(version, "verified pre-upgrade snapshot");
    Ok(())
}

struct SnapshotFile(PathBuf);

impl SnapshotFile {
    fn reserve(path: &Path) -> std::io::Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path)?;
        Ok(Self(path.to_owned()))
    }

    fn publish(&self, dest: &Path) -> std::io::Result<()> {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&self.0)?
            .sync_all()?;
        std::fs::rename(&self.0, dest)?;
        #[cfg(unix)]
        if let Some(dir) = dest.parent() {
            std::fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    }
}

impl Drop for SnapshotFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn verify_snapshot(path: &Path, metrics: bool) -> Result<(), DbError> {
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if metrics {
        crate::db::verify_metrics_schema(&conn)?;
    } else {
        let version = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))?;
        crate::db::verify_main_schema(&conn, version)?;
    }
    crate::db::check_integrity(&conn)?;
    Ok(())
}

pub async fn daily_backup(main: &SqliteStore, root: &Path, date: time::Date) -> Result<(), String> {
    daily_snapshot(main, root, date, false).await
}

pub async fn daily_metrics_backup(
    metrics: &SqliteStore,
    root: &Path,
    date: time::Date,
) -> Result<(), String> {
    daily_snapshot(metrics, root, date, true).await
}

async fn daily_snapshot(
    store: &SqliteStore,
    root: &Path,
    date: time::Date,
    metrics: bool,
) -> Result<(), String> {
    use tokio::fs;
    let dir = root.join("backup");
    if dir.is_symlink() {
        return Err("invalid snapshot directory".into());
    }
    fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
    let prefix = if metrics { "metrics-" } else { "ghosthand-" };
    let target = dir.join(format!(
        "{prefix}{:04}{:02}{:02}.db",
        date.year(),
        date.month() as u8,
        date.day()
    ));
    if target.is_symlink() || (target.exists() && !target.is_file()) {
        return Err("invalid snapshot destination".into());
    }
    let existing = target.clone();
    let valid = target.is_file()
        && tokio::task::spawn_blocking(move || verify_snapshot(&existing, metrics))
            .await
            .map_err(|e| e.to_string())?
            .is_ok();
    if !valid {
        if target.exists() {
            tracing::warn!(
                metrics,
                "existing daily snapshot failed validation, rebuilding"
            );
        }
        let staging =
            SnapshotFile::reserve(&dir.join(format!(".snapshot-{}.tmp", gh_protocol::new_id())))
                .map_err(|e| e.to_string())?;
        backup_sqlite(store, &staging.0)
            .await
            .map_err(|e| e.to_string())?;
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            verify_snapshot(&staging.0, metrics).map_err(|e| e.to_string())?;
            staging.publish(&target).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())??;
    }
    let mut list = fs::read_dir(&dir).await.map_err(|e| e.to_string())?;
    let mut daily = Vec::new();
    while let Some(file) = list.next_entry().await.map_err(|e| e.to_string())? {
        let filename = file.file_name();
        let Some(stamp) = filename
            .to_str()
            .and_then(|v| v.strip_prefix(prefix))
            .and_then(|v| v.strip_suffix(".db"))
        else {
            continue;
        };
        if stamp.len() != 8 || !stamp.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(month) = time::Month::try_from(stamp[4..6].parse::<u8>().unwrap_or_default()) else {
            continue;
        };
        let Ok(day) = time::Date::from_calendar_date(
            stamp[..4].parse().unwrap_or_default(),
            month,
            stamp[6..].parse().unwrap_or_default(),
        ) else {
            continue;
        };
        if day <= date && file.file_type().await.is_ok_and(|t| t.is_file()) {
            daily.push(file.path())
        }
    }
    daily.sort();
    for path in daily.iter().take(daily.len().saturating_sub(7)) {
        fs::remove_file(path).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
