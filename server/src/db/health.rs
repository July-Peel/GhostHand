//! 数据库就绪探活、完整性核验、外键检查与严格只读目录验证（D2 修复）。

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

use crate::db::migrate::{list_user_tables, verify_critical_columns};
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

/// 严格只读模式验证数据目录：不建库、不迁移、不创建任何密钥文件、不修改磁盘字节（D2 修复）。
pub fn verify_readonly_data_dir(data_dir: &Path) -> Result<DbHealthReport, String> {
    let main_path = data_dir.join("ghosthand.db");
    if !main_path.is_file() {
        return Err(format!("主数据库不存在：{}", main_path.display()));
    }
    let conn = Connection::open_with_flags(
        &main_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("只读打开 ghosthand.db 失败：{e}"))?;

    let main_user_version: i32 = conn
        .query_row("PRAGMA user_version;", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let integrity: String = conn
        .query_row("PRAGMA integrity_check;", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let mut fk_stmt = conn
        .prepare("PRAGMA foreign_key_check;")
        .map_err(|e| e.to_string())?;
    let main_fk_violations = fk_stmt
        .query_map([], |_| Ok(()))
        .map_err(|e| e.to_string())?
        .count();

    if main_user_version == 16 {
        verify_critical_columns(&conn).map_err(|e| e.to_string())?;
    }

    let tables = list_user_tables(&conn).map_err(|e| e.to_string())?;
    let mut main_table_counts = BTreeMap::new();
    for table in tables {
        let sql = format!("SELECT COUNT(*) FROM \"{table}\"");
        let count: i64 = conn
            .query_row(&sql, [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        main_table_counts.insert(table, count);
    }

    let metrics_path = data_dir.join("metrics.db");
    let (metrics_ready, metrics_error) = if metrics_path.is_file() {
        match Connection::open_with_flags(
            &metrics_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            Ok(mc) => match mc.query_row("PRAGMA user_version;", [], |r| r.get::<_, i32>(0)) {
                Ok(1) => (true, None),
                Ok(v) => (false, Some(format!("unexpected metrics user_version {v}"))),
                Err(e) => (false, Some(e.to_string())),
            },
            Err(e) => (false, Some(e.to_string())),
        }
    } else {
        (false, Some("metrics.db not present".into()))
    };

    Ok(DbHealthReport {
        main_user_version,
        main_integrity_ok: integrity == "ok",
        main_fk_violations,
        main_table_counts,
        main_writer_queue_depth: 0,
        metrics_ready,
        metrics_error,
        metrics_writer_queue_depth: 0,
    })
}
