//! Database readiness, PRAGMA integrity_check, foreign_key_check, and table row summary.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::db::migrate::list_user_tables;
use crate::db::open::{DbError, DbStores, SqliteStore};

#[derive(Debug, Clone, Serialize)]
pub struct DbHealthReport {
    pub main_user_version: i32,
    pub main_integrity_ok: bool,
    pub main_fk_violations: usize,
    pub main_table_counts: BTreeMap<String, i64>,
    pub main_writer_queue_depth: usize,
    pub metrics_ready: bool,
    pub metrics_error: Option<String>,
    pub metrics_writer_queue_depth: usize,
}

pub async fn check_ready(store: &SqliteStore) -> bool {
    store
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT 1 FROM users LIMIT 1")?;
            let mut rows = stmt.query([])?;
            let _ = rows.next()?;
            Ok(())
        })
        .await
        .is_ok()
}

pub async fn inspect_health(stores: &DbStores) -> Result<DbHealthReport, DbError> {
    let (main_user_version, main_integrity_ok, main_fk_violations, main_table_counts) = stores
        .main
        .read(|conn| {
            let version: i32 = conn.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
            let integrity: String = conn.query_row("PRAGMA integrity_check;", [], |r| r.get(0))?;
            let mut fk_stmt = conn.prepare("PRAGMA foreign_key_check;")?;
            let fk_count = fk_stmt.query_map([], |_| Ok(()))?.count();

            let tables = list_user_tables(conn).unwrap_or_default();
            let mut counts = BTreeMap::new();
            for table in tables {
                let sql = format!("SELECT COUNT(*) FROM \"{table}\"");
                let count: i64 = conn.query_row(&sql, [], |r| r.get(0))?;
                counts.insert(table, count);
            }
            Ok((version, integrity == "ok", fk_count, counts))
        })
        .await?;

    Ok(DbHealthReport {
        main_user_version,
        main_integrity_ok,
        main_fk_violations,
        main_table_counts,
        main_writer_queue_depth: stores.main.writer_queue_depth(),
        metrics_ready: stores.metrics.is_some(),
        metrics_error: stores.metrics_error.clone(),
        metrics_writer_queue_depth: stores
            .metrics
            .as_ref()
            .map(|m| m.writer_queue_depth())
            .unwrap_or(0),
    })
}
