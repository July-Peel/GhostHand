//! 浏览器 SSE 事件写入、2000 条保留裁剪与游标断线回放逻辑实现（对齐 Go `workbench/events.go`）。

use rusqlite::{params, Transaction};

use crate::db::{DbError, SqliteStore};
use crate::workbench::events_models::{BrowserEventRow, EventWindow};

/// `browser_events` 表最大保留记录数，与 Go `eventRetention = 2000` 保持一致。
pub const EVENT_RETENTION: i64 = 2000;

/// 单次游标补发查询的最大分页条数，与 Go `LIMIT 100` 保持一致。
pub const EVENT_PAGE_LIMIT: i64 = 100;

/// 浏览器 SSE 重连提示间隔（毫秒）。
pub const SSE_RETRY_MS: u64 = 3000;

/// 浏览器 SSE 心跳注释周期（秒）。
pub const SSE_HEARTBEAT_SECS: u64 = 15;

/// 纯函数判定客户端传入的 `Last-Event-ID` 游标是否仍在可安全补发窗口内。
/// 返回 `None` 表示客户端需要接收 `refresh` 全量刷新并将游标重置为 `latest`。
pub fn resume_cursor(header: Option<&str>, oldest: i64, latest: i64) -> Option<i64> {
    let raw = header?.trim();
    if raw.is_empty() {
        return None;
    }
    let last = raw.parse::<i64>().ok()?;
    if latest == 0 {
        return (last == 0).then_some(0);
    }
    (last >= 0 && last <= latest && last >= oldest.saturating_sub(1)).then_some(last)
}

/// 在业务写事务内写入一条 `device.changed` 事件并按 2000 条窗口裁剪旧记录。
pub fn record_change_in_tx(tx: &Transaction<'_>, device_id: &str) -> rusqlite::Result<i64> {
    record_typed_event_in_tx(tx, device_id, "device.changed", "{}")
}

/// 在业务写事务内写入指定类型与 JSON 载荷的浏览器事件并裁剪超出保留窗口的历史事件。
pub fn record_typed_event_in_tx(
    tx: &Transaction<'_>,
    device_id: &str,
    event_type: &str,
    payload_json: &str,
) -> rusqlite::Result<i64> {
    tx.execute(
        "INSERT INTO browser_events(device_id, event_type, payload_json) VALUES (?1, ?2, ?3)",
        params![device_id, event_type, payload_json],
    )?;
    let id = tx.last_insert_rowid();
    tx.execute(
        "DELETE FROM browser_events WHERE id <= (SELECT COALESCE(MAX(id), 0) FROM browser_events) - ?1",
        params![EVENT_RETENTION],
    )?;
    Ok(id)
}

/// 查询当前 `browser_events` 表的有效游标窗口 `[oldest, latest]`。
pub async fn event_window(main: &SqliteStore) -> Result<EventWindow, DbError> {
    main.read(|conn| {
        conn.query_row(
            "SELECT COALESCE(MIN(id), 0), COALESCE(MAX(id), 0) FROM browser_events",
            [],
            |r| {
                Ok(EventWindow {
                    oldest: r.get(0)?,
                    latest: r.get(1)?,
                })
            },
        )
    })
    .await
}

/// 按游标升序分页读取 `id > after_id` 的事件记录，并按 `include_demo` 应用演示设备过滤。
pub async fn events_after(
    main: &SqliteStore,
    after_id: i64,
    include_demo: bool,
) -> Result<Vec<BrowserEventRow>, DbError> {
    let demo_flag: i64 = if include_demo { 1 } else { 0 };
    main.read(move |conn| {
        let mut stmt = conn.prepare(
            "SELECT e.id, e.device_id, e.event_type, e.payload_json
             FROM browser_events e
             JOIN devices d ON d.id = e.device_id
             WHERE e.id > ?1 AND (d.is_demo = 0 OR ?2 = 1)
             ORDER BY e.id ASC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![after_id, demo_flag, EVENT_PAGE_LIMIT], |r| {
            Ok(BrowserEventRow {
                id: r.get(0)?,
                device_id: r.get(1)?,
                event_type: r.get(2)?,
                payload_json: r.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::resume_cursor;

    /// 校验 A05 手册表格中的所有游标边界条件。
    #[test]
    fn resume_cursor_matches_manual_table() {
        assert_eq!(resume_cursor(None, 101, 300), None);
        assert_eq!(resume_cursor(Some(""), 101, 300), None);
        assert_eq!(resume_cursor(Some("abc"), 101, 300), None);
        assert_eq!(resume_cursor(Some("-1"), 101, 300), None);
        assert_eq!(resume_cursor(Some("99"), 101, 300), None);
        assert_eq!(resume_cursor(Some("301"), 101, 300), None);
        assert_eq!(resume_cursor(Some("100"), 101, 300), Some(100));
        assert_eq!(resume_cursor(Some("298"), 101, 300), Some(298));
        assert_eq!(resume_cursor(Some("300"), 101, 300), Some(300));
        assert_eq!(resume_cursor(Some("0"), 0, 0), Some(0));
        assert_eq!(resume_cursor(Some("1"), 0, 0), None);
    }
}
