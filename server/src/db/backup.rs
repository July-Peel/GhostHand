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
