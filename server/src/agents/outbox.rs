//! 控制器可靠消息队列（`outbox`）读写与序号分配工具，严格对齐旧版 Go `workbench.Enqueue` 与 2.0 探针隔离红线。

use gh_protocol::{Envelope, MessageType};
use rusqlite::{params, Transaction};
use serde::Serialize;

use crate::db::{DbError, SqliteStore};

/// 在主库事务内为指定设备分配递增 `controller_seq` 并写入 `outbox`；严禁 2.0 探针与音乐作业帧进入 `outbox`。
pub fn enqueue_outbox_in_tx<T: Serialize>(
    tx: &Transaction<'_>,
    device_id: &str,
    msg_type: MessageType,
    payload: &T,
) -> Result<u64, rusqlite::Error> {
    if msg_type.is_probe_message() || msg_type.is_music_job_message() {
        return Err(rusqlite::Error::InvalidParameterName(
            "2.0 probe and music job frames must never enter outbox".into(),
        ));
    }
    // Keep room for one terminal control frame per outstanding assignment.
    // Assignment insertion and enqueue share the same transaction, so the new
    // task is counted explicitly here. Never evict an unacknowledged frame.
    let release = matches!(
        msg_type,
        MessageType::TaskCancel | MessageType::McpTaskFinish
    );
    let assigning = msg_type == MessageType::TaskAssign;
    let full: bool = tx.query_row(
        "SELECT (SELECT count(*) FROM outbox WHERE device_id=?1)
             + CASE WHEN ?2 THEN 0 ELSE (
                 SELECT count(*) FROM tasks WHERE device_id=?1 AND assign_seq IS NOT NULL
                   AND state IN ('queued','dispatched','running','paused','waiting_user')
               ) END + ?3 >= 256",
        params![device_id, release, assigning],
        |r| r.get(0),
    )?;
    if full {
        return Err(rusqlite::Error::InvalidParameterName(
            "E_BUSY:outbox".into(),
        ));
    }
    let mut frame = Envelope::new(msg_type, payload)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let seq: i64 = tx.query_row(
        "UPDATE devices SET controller_seq = controller_seq + 1 WHERE id = ?1 AND controller_seq BETWEEN 0 AND 9223372036854775806 RETURNING controller_seq",
        params![device_id],
        |r| r.get(0),
    )?;
    frame.seq = seq.max(0) as u64;
    let raw = serde_json::to_string(&frame)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    tx.execute(
        "INSERT INTO outbox(device_id, seq, envelope_json) VALUES (?1, ?2, ?3)",
        params![device_id, seq, raw],
    )?;
    Ok(frame.seq)
}

/// 批量读取指定设备尚未发送给当前连接的 `outbox` 有序可靠帧（`seq > after_seq`，单批上限 128 帧）。
pub async fn load_outbox_batch(
    main: &SqliteStore,
    device_id: &str,
    after_seq: u64,
) -> Result<Vec<(u64, Envelope)>, DbError> {
    let dev = device_id.to_owned();
    let after = i64::try_from(after_seq).map_err(|_| rusqlite::Error::InvalidQuery)?;
    main.read(move |conn| {
        let mut stmt = conn.prepare(
            "SELECT seq, envelope_json FROM outbox
             WHERE device_id = ?1 AND seq > ?2
             ORDER BY seq ASC LIMIT 128",
        )?;
        let rows = stmt.query_map(params![dev, after], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for item in rows {
            let (seq, raw) = item?;
            let frame = serde_json::from_str::<Envelope>(&raw)
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            if seq <= 0
                || seq as u64 != after_seq + out.len() as u64 + 1
                || frame.seq != seq as u64
                || frame.validate().is_err()
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            out.push((frame.seq, frame));
        }
        Ok(out)
    })
    .await
}
