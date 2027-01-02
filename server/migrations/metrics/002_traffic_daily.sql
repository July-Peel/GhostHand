-- GhostHand 2.10 Metrics Database Migration v1 -> v2 (persistent daily traffic table)

CREATE TABLE traffic_daily (
  device_id TEXT NOT NULL,
  day TEXT NOT NULL CHECK(length(day) = 10),
  rx_bytes INTEGER NOT NULL DEFAULT 0 CHECK(rx_bytes >= 0),
  tx_bytes INTEGER NOT NULL DEFAULT 0 CHECK(tx_bytes >= 0),
  updated_at INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(device_id, day)
) WITHOUT ROWID;
CREATE INDEX traffic_daily_day ON traffic_daily(day);

INSERT INTO traffic_daily(device_id, day, rx_bytes, tx_bytes, updated_at)
SELECT
  device_id,
  strftime('%Y-%m-%d', bucket_ms / 1000, 'unixepoch', 'localtime') AS day,
  SUM(rx_bytes) AS rx_bytes,
  SUM(tx_bytes) AS tx_bytes,
  MAX(bucket_ms) AS updated_at
FROM (
  SELECT device_id, bucket_ms, rx_bytes, tx_bytes
  FROM metric_buckets
  WHERE step_ms = 3600000 AND (rx_bytes > 0 OR tx_bytes > 0)
  UNION ALL
  SELECT m.device_id, m.bucket_ms, m.rx_bytes, m.tx_bytes
  FROM metric_buckets m
  WHERE m.step_ms = 60000 AND (m.rx_bytes > 0 OR m.tx_bytes > 0)
    AND NOT EXISTS (
      SELECT 1 FROM metric_buckets h
      WHERE h.device_id = m.device_id
        AND h.step_ms = 3600000
        AND h.bucket_ms = (m.bucket_ms / 3600000) * 3600000
    )
)
GROUP BY device_id, day;

PRAGMA user_version=2;
