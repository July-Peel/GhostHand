//! Persistent daily/monthly traffic summaries and calendar queries backed by `traffic_daily`.
//! Natural days and natural months are partitioned using the server's local timezone via SQLite
//! `strftime(..., 'unixepoch', 'localtime')`.

use gh_protocol::now_unix_ms;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::db::{DbError, SqliteStore};

/// Upper bound for a single reconnect/restart gap delta to guard against corrupt OS counters (100 TiB).
pub(crate) const MAX_GAP_TRAFFIC_DELTA_BYTES: u64 = 100 * 1024 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct DeviceTrafficTotals {
    pub today_rx_bytes: u64,
    pub today_tx_bytes: u64,
    pub month_rx_bytes: u64,
    pub month_tx_bytes: u64,
    pub total_rx_bytes: u64,
    pub total_tx_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrafficDayDto {
    pub day: String,
    pub rx_bytes: String,
    pub tx_bytes: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrafficCalendarDto {
    pub device_id: String,
    pub month: String,
    pub today: String,
    pub month_rx_bytes: String,
    pub month_tx_bytes: String,
    pub today_rx_bytes: String,
    pub today_tx_bytes: String,
    pub total_rx_bytes: String,
    pub total_tx_bytes: String,
    pub earliest_month: Option<String>,
    pub days: Vec<TrafficDayDto>,
}

/// Validate a `YYYY-MM` natural month string.
pub fn is_valid_month_key(month: &str) -> bool {
    let bytes = month.as_bytes();
    if bytes.len() != 7 || bytes[4] != b'-' {
        return false;
    }
    let Ok(year) = month[0..4].parse::<u32>() else {
        return false;
    };
    let Ok(m) = month[5..7].parse::<u32>() else {
        return false;
    };
    (1970..=2100).contains(&year) && (1..=12).contains(&m)
}

/// Credit `(rx_bytes, tx_bytes)` to the server-local calendar day corresponding to `ts_ms`.
pub(crate) fn add_daily_traffic_in_tx(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
    ts_ms: i64,
    rx_bytes: i64,
    tx_bytes: i64,
    updated_at: i64,
) -> Result<(), rusqlite::Error> {
    if rx_bytes <= 0 && tx_bytes <= 0 {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO traffic_daily(device_id, day, rx_bytes, tx_bytes, updated_at)
         VALUES (
            ?1,
            strftime('%Y-%m-%d', ?2 / 1000, 'unixepoch', 'localtime'),
            ?3,
            ?4,
            ?5
         )
         ON CONFLICT(device_id, day) DO UPDATE SET
            rx_bytes = rx_bytes + excluded.rx_bytes,
            tx_bytes = tx_bytes + excluded.tx_bytes,
            updated_at = MAX(updated_at, excluded.updated_at)",
        params![device_id, ts_ms, rx_bytes.max(0), tx_bytes.max(0), updated_at],
    )?;
    Ok(())
}

/// Read today / current natural month / all-time persisted traffic totals for one device.
pub(crate) fn read_device_traffic_totals_in_tx(
    conn: &rusqlite::Connection,
    device_id: &str,
    now_ms: i64,
) -> Result<DeviceTrafficTotals, rusqlite::Error> {
    let row = conn.query_row(
        "WITH cur AS (
            SELECT
                strftime('%Y-%m-%d', ?2 / 1000, 'unixepoch', 'localtime') AS today,
                strftime('%Y-%m', ?2 / 1000, 'unixepoch', 'localtime') AS month_prefix
         )
         SELECT
            COALESCE(SUM(CASE WHEN t.day = cur.today THEN t.rx_bytes ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN t.day = cur.today THEN t.tx_bytes ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN substr(t.day, 1, 7) = cur.month_prefix THEN t.rx_bytes ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN substr(t.day, 1, 7) = cur.month_prefix THEN t.tx_bytes ELSE 0 END), 0),
            COALESCE(SUM(t.rx_bytes), 0),
            COALESCE(SUM(t.tx_bytes), 0)
         FROM traffic_daily t, cur
         WHERE t.device_id = ?1",
        params![device_id, now_ms],
        |r| {
            Ok(DeviceTrafficTotals {
                today_rx_bytes: r.get::<_, i64>(0)?.max(0) as u64,
                today_tx_bytes: r.get::<_, i64>(1)?.max(0) as u64,
                month_rx_bytes: r.get::<_, i64>(2)?.max(0) as u64,
                month_tx_bytes: r.get::<_, i64>(3)?.max(0) as u64,
                total_rx_bytes: r.get::<_, i64>(4)?.max(0) as u64,
                total_tx_bytes: r.get::<_, i64>(5)?.max(0) as u64,
            })
        },
    )?;
    Ok(row)
}

/// Query daily traffic breakdown for one device in a server-local natural month (`YYYY-MM`).
pub async fn query_traffic_calendar(
    metrics: &SqliteStore,
    device_id: &str,
    requested_month: Option<String>,
) -> Result<TrafficCalendarDto, DbError> {
    let dev = device_id.to_owned();
    let now_ms = now_unix_ms();

    metrics
        .read(move |conn| {
            let (today, current_month): (String, String) = conn.query_row(
                "SELECT
                    strftime('%Y-%m-%d', ?1 / 1000, 'unixepoch', 'localtime'),
                    strftime('%Y-%m', ?1 / 1000, 'unixepoch', 'localtime')",
                params![now_ms],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let target_month = requested_month
                .filter(|m| is_valid_month_key(m))
                .unwrap_or(current_month);

            let mut stmt = conn.prepare(
                "SELECT day, rx_bytes, tx_bytes
                 FROM traffic_daily
                 WHERE device_id = ?1 AND substr(day, 1, 7) = ?2
                 ORDER BY day ASC",
            )?;
            let rows = stmt.query_map(params![dev, target_month], |r| {
                let day: String = r.get(0)?;
                let rx = r.get::<_, i64>(1)?.max(0) as u64;
                let tx = r.get::<_, i64>(2)?.max(0) as u64;
                Ok((day, rx, tx))
            })?;

            let mut days = Vec::new();
            let mut month_rx: u64 = 0;
            let mut month_tx: u64 = 0;
            for item in rows {
                let (day, rx, tx) = item?;
                month_rx = month_rx.saturating_add(rx);
                month_tx = month_tx.saturating_add(tx);
                days.push(TrafficDayDto {
                    day,
                    rx_bytes: rx.to_string(),
                    tx_bytes: tx.to_string(),
                });
            }

            let totals = read_device_traffic_totals_in_tx(conn, &dev, now_ms)?;
            let earliest_month: Option<String> = conn
                .query_row(
                    "SELECT MIN(substr(day, 1, 7)) FROM traffic_daily WHERE device_id = ?1",
                    params![dev],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();

            Ok(TrafficCalendarDto {
                device_id: dev,
                month: target_month,
                today,
                month_rx_bytes: month_rx.to_string(),
                month_tx_bytes: month_tx.to_string(),
                today_rx_bytes: totals.today_rx_bytes.to_string(),
                today_tx_bytes: totals.today_tx_bytes.to_string(),
                total_rx_bytes: totals.total_rx_bytes.to_string(),
                total_tx_bytes: totals.total_tx_bytes.to_string(),
                earliest_month,
                days,
            })
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_month_keys() {
        assert!(is_valid_month_key("2027-01"));
        assert!(is_valid_month_key("2026-12"));
        assert!(!is_valid_month_key("2027-00"));
        assert!(!is_valid_month_key("2027-13"));
        assert!(!is_valid_month_key("2027-1"));
        assert!(!is_valid_month_key("2027/01"));
    }
}
