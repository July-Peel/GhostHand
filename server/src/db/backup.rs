//! Hot SQLite backups via `VACUUM INTO` (safe while WAL writers are active).

use std::path::Path;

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

/// Take a consistent snapshot including committed WAL pages before the first v16 write.
pub(super) fn backup_before_upgrade(
    conn: &rusqlite::Connection,
    data_dir: &Path,
) -> Result<(), DbError> {
    use crate::db::{check_integrity, verify_main_schema, MAIN_LEGACY_VERSION};
    let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != MAIN_LEGACY_VERSION {
        return Ok(());
    }
    verify_main_schema(conn, version)?;
    let dest = data_dir.join(format!("ghosthand-v15-{}.db", gh_protocol::new_id()));
    conn.execute("VACUUM INTO ?1", [dest.to_string_lossy().as_ref()])?;
    let backup =
        rusqlite::Connection::open_with_flags(&dest, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let copied = backup.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if copied != version {
        return Err(crate::db::MigrateError::UnsupportedMainVersion(copied).into());
    }
    verify_main_schema(&backup, copied)?;
    check_integrity(&backup)?;
    tracing::info!(path = %dest.display(), "verified pre-upgrade v15 snapshot");
    Ok(())
}

/// The Go daily backup namespace is separate from the pre-upgrade snapshot.
pub async fn daily_backup(main:&SqliteStore,root:&Path,date:time::Date)->Result<(),String>{
    use tokio::fs;
    let dir=root.join("backup");
    fs::create_dir_all(&dir).await.map_err(|e|e.to_string())?;
    let target=dir.join(format!("ghosthand-{:04}{:02}{:02}.db",date.year(),date.month() as u8,date.day()));
    if !fs::try_exists(&target).await.map_err(|e|e.to_string())?{
        let staging=dir.join(format!(".snapshot-{}.tmp",gh_protocol::new_id()));
        let snapshot=async{
            backup_sqlite(main,&staging).await.map_err(|e|e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&staging,std::fs::Permissions::from_mode(0o600)).await.map_err(|e|e.to_string())?;
            }
            let copy=staging.clone();
            tokio::task::spawn_blocking(move||->Result<(),DbError>{
                let db=rusqlite::Connection::open_with_flags(copy,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                crate::db::check_integrity(&db)?;
                Ok(())
            }).await.map_err(|e|e.to_string())?.map_err(|e|e.to_string())?;
            fs::rename(&staging,&target).await.map_err(|e|e.to_string())
        }.await;
        if snapshot.is_err(){let _=fs::remove_file(&staging).await;}
        snapshot?;
    }
    let mut list=fs::read_dir(&dir).await.map_err(|e|e.to_string())?;
    let mut daily=Vec::new();
    while let Some(file)=list.next_entry().await.map_err(|e|e.to_string())?{
        let filename=file.file_name();
        let Some(stamp)=filename.to_str().and_then(|v|v.strip_prefix("ghosthand-")).and_then(|v|v.strip_suffix(".db")) else{continue};
        if stamp.len()!=8 || !stamp.bytes().all(|b|b.is_ascii_digit()){continue}
        let Ok(month)=time::Month::try_from(stamp[4..6].parse::<u8>().unwrap_or_default()) else{continue};
        let Ok(day)=time::Date::from_calendar_date(stamp[..4].parse().unwrap_or_default(),month,stamp[6..].parse().unwrap_or_default()) else{continue};
        if day<=date && file.file_type().await.is_ok_and(|t|t.is_file()){daily.push(file.path())}
    }
    daily.sort();
    for path in daily.iter().take(daily.len().saturating_sub(7)){
        fs::remove_file(path).await.map_err(|e|e.to_string())?;
    }
    Ok(())
}
