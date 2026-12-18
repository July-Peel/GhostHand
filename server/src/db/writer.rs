//! Dedicated single-thread serial SQLite writer with bounded queue depth observability.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use rusqlite::Connection;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Error)]
pub enum WriterError {
    #[error("database writer thread closed")]
    Closed,
    #[error("database write queue is full (capacity {0})")]
    QueueFull(usize),
}

type WriteTask = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

#[derive(Clone)]
pub struct DbWriter {
    tx: mpsc::Sender<WriteTask>,
    depth: Arc<AtomicUsize>,
    capacity: usize,
}

impl DbWriter {
    pub fn spawn(name: impl Into<String>, mut conn: Connection, capacity: usize) -> Self {
        let (tx, mut rx) = mpsc::channel::<WriteTask>(capacity);
        let depth = Arc::new(AtomicUsize::new(0));
        let depth_worker = Arc::clone(&depth);
        let thread_name = name.into();

        thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                while let Some(job) = rx.blocking_recv() {
                    depth_worker.fetch_sub(1, Ordering::Relaxed);
                    job(&mut conn);
                }
            })
            .expect("spawn sqlite writer thread");

        Self {
            tx,
            depth,
            capacity,
        }
    }

    pub fn queue_depth(&self) -> usize {
        self.depth.load(Ordering::Relaxed)
    }

    /// Execute a closure exclusively on the single write connection and await its result.
    pub async fn exec<T, E, F>(&self, f: F) -> Result<Result<T, E>, WriterError>
    where
        T: Send + 'static,
        E: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, E> + Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        let task: WriteTask = Box::new(move |conn| {
            let outcome = f(conn);
            let _ = reply_tx.send(outcome);
        });
        self.depth.fetch_add(1, Ordering::Relaxed);
        if self.tx.send(task).await.is_err() {
            self.depth.fetch_sub(1, Ordering::Relaxed);
            return Err(WriterError::Closed);
        }
        reply_rx.await.map_err(|_| WriterError::Closed)
    }

    /// Non-blocking enqueue for drop-tolerant telemetry writes (e.g. probe ingest backpressure).
    pub fn try_exec<T, E, F>(&self, f: F) -> Result<oneshot::Receiver<Result<T, E>>, WriterError>
    where
        T: Send + 'static,
        E: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, E> + Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        let task: WriteTask = Box::new(move |conn| {
            let outcome = f(conn);
            let _ = reply_tx.send(outcome);
        });
        self.depth.fetch_add(1, Ordering::Relaxed);
        match self.tx.try_send(task) {
            Ok(()) => Ok(reply_rx),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.depth.fetch_sub(1, Ordering::Relaxed);
                Err(WriterError::QueueFull(self.capacity))
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.depth.fetch_sub(1, Ordering::Relaxed);
                Err(WriterError::Closed)
            }
        }
    }
}
