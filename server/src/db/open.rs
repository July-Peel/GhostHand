//! Dual database handle (`DbStores`) managing `ghosthand.db` (v16) and `metrics.db` (v1).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{Connection, OpenFlags};
use thiserror::Error;
use tokio::sync::{broadcast, Semaphore};

use crate::db::migrate::{
    configure_connection, migrate_main_db, migrate_metrics_db, MigrateError, MigrationLock,
};
use crate::db::writer::{DbWriter, WriterError};

#[derive(Debug, Error)]
pub enum DbError {
    #[error("无法解密集成配置凭证。")]
    InvalidCredential,
    #[error("migration failed: {0}")]
    Migrate(#[from] MigrateError),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("writer error: {0}")]
    Writer(#[from] WriterError),
    #[error("blocking task join error: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("metrics database is unavailable (degraded mode)")]
    MetricsUnavailable,
}

/// Bounded read-only SQLite connection pool + single serial writer.
#[derive(Clone)]
pub struct SqliteStore {
    path: PathBuf,
    writer: DbWriter,
    read_permits: Arc<Semaphore>,
    changed_tx: broadcast::Sender<()>,
}

impl SqliteStore {
    fn open_with_writer(path: PathBuf, writer_name: &str, conn: Connection, queue_cap: usize) -> Self {
        let writer = DbWriter::spawn(writer_name, conn, queue_cap);
        let (changed_tx, _) = broadcast::channel(64);
        Self {
            path,
            writer,
            read_permits: Arc::new(Semaphore::new(4)),
            changed_tx,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn writer_queue_depth(&self) -> usize {
        self.writer.queue_depth()
    }

    pub fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.changed_tx.subscribe()
    }

    pub fn notify_changed(&self) {
        let _ = self.changed_tx.send(());
    }

    /// Execute a read-only query on a bounded `SQLITE_OPEN_READ_ONLY` connection.
    pub async fn read<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, rusqlite::Error> + Send + 'static,
    {
        let _permit = self
            .read_permits
            .clone()
            .acquire_owned()
            .await
            .expect("semaphore never closed");
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let conn = Connection::open_with_flags(
                &path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            configure_connection(&conn).map_err(|_| rusqlite::Error::InvalidQuery)?;
            f(&conn)
        })
        .await?
        .map_err(DbError::Sqlite)
    }

    /// Execute an atomic write transaction on the dedicated serial writer.
    pub async fn write<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, rusqlite::Error> + Send + 'static,
    {
        let outcome = self
            .writer
            .exec(move |conn| {
                let tx = conn.transaction()?;
                let val = f(&tx)?;
                tx.commit()?;
                Ok::<T, rusqlite::Error>(val)
            })
            .await?;
        let val = outcome.map_err(DbError::Sqlite)?;
        self.notify_changed();
        Ok(val)
    }

    /// Execute a write closure with a custom application error type `E`.
    pub async fn write_result<T, E, F>(&self, f: F) -> Result<Result<T, E>, DbError>
    where
        T: Send + 'static,
        E: Send + 'static,
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, E> + Send + 'static,
    {
        let outer = self
            .writer
            .exec(move |conn| {
                let tx = conn.transaction()?;
                match f(&tx) {
                    Ok(val) => {
                        tx.commit()?;
                        Ok(Ok(val))
                    }
                    Err(app_err) => {
                        let _ = tx.rollback();
                        Ok(Err(app_err))
                    }
                }
            })
            .await?;
        match outer.map_err(DbError::Sqlite)? {
            Ok(val) => {
                self.notify_changed();
                Ok(Ok(val))
            }
            Err(app_err) => Ok(Err(app_err)),
        }
    }

    /// Access the raw writer connection for maintenance operations like `VACUUM INTO`.
    pub async fn exec_maintenance<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, rusqlite::Error> + Send + 'static,
    {
        let outcome = self.writer.exec(f).await?;
        outcome.map_err(DbError::Sqlite)
    }
}

/// Top-level dual store container.
/// If `metrics.db` fails migration while `ghosthand.db` succeeds, `metrics` is `None` (degraded mode,
/// Stage 3 §3.1 #5: main remains at v16, probe collection disabled, core chat/devices keep working).
#[derive(Clone)]
pub struct DbStores {
    pub main: SqliteStore,
    pub metrics: Option<SqliteStore>,
    pub metrics_error: Option<String>,
}

impl DbStores {
    pub fn open(data_dir: &Path) -> Result<Self, DbError> {
        fs::create_dir_all(data_dir).map_err(MigrateError::Io)?;
        let _lock = MigrationLock::acquire(data_dir)?;

        let main_path = data_dir.join("ghosthand.db");
        let mut main_conn = Connection::open(&main_path)?;
        super::backup::backup_before_upgrade(&main_conn, data_dir)?;
        migrate_main_db(&mut main_conn)?;
        let main = SqliteStore::open_with_writer(main_path, "gh-main-writer", main_conn, 512);

        let metrics_path = data_dir.join("metrics.db");
        let (metrics, metrics_error) = match Connection::open(&metrics_path)
            .map_err(MigrateError::Sqlite)
            .and_then(|mut c| {
                migrate_metrics_db(&mut c)?;
                Ok(c)
            }) {
            Ok(conn) => (
                Some(SqliteStore::open_with_writer(
                    metrics_path,
                    "gh-metrics-writer",
                    conn,
                    2048,
                )),
                None,
            ),
            Err(err) => {
                tracing::error!(error = %err, "metrics.db migration failed; starting in probe-degraded mode");
                (None, Some(err.to_string()))
            }
        };

        Ok(Self {
            main,
            metrics,
            metrics_error,
        })
    }

    pub fn metrics_store(&self) -> Result<&SqliteStore, DbError> {
        self.metrics.as_ref().ok_or(DbError::MetricsUnavailable)
    }
}
