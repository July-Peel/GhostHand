-- GhostHand 2.0 Metrics Database Migration v0 -> v1 (4 tables)

CREATE TABLE tcping_samples (
  device_id TEXT NOT NULL,
  target_id TEXT NOT NULL,
  conn_gen INTEGER NOT NULL CHECK(conn_gen >= 0),
  revision INTEGER NOT NULL CHECK(revision >= 0),
  sample_no INTEGER NOT NULL CHECK(sample_no > 0),
  sampled_at INTEGER NOT NULL,
  received_at INTEGER NOT NULL,
  family TEXT NOT NULL CHECK(family IN ('ipv4','ipv6','unknown')),
  effective_interval_ms INTEGER NOT NULL CHECK(effective_interval_ms BETWEEN 5000 AND 3600000),
  outcome TEXT NOT NULL CHECK(outcome IN
    ('ok','timeout','refused','connect_error','dns_error','local_error')),
  latency_us INTEGER,
  dns_us INTEGER CHECK(dns_us IS NULL OR dns_us >= 0),
  PRIMARY KEY(device_id,target_id,conn_gen,sample_no),
  CHECK((outcome='ok' AND latency_us IS NOT NULL AND latency_us >= 0)
     OR (outcome<>'ok' AND latency_us IS NULL))
) WITHOUT ROWID;
CREATE INDEX tcp_sample_window ON tcping_samples(device_id,target_id,received_at);
CREATE INDEX tcp_sample_retention ON tcping_samples(received_at);

CREATE TABLE tcping_buckets (
  device_id TEXT NOT NULL,
  target_id TEXT NOT NULL,
  step_ms INTEGER NOT NULL CHECK(step_ms IN (60000,3600000)),
  bucket_ms INTEGER NOT NULL CHECK(bucket_ms >= 0 AND bucket_ms % step_ms = 0),
  ok_n INTEGER NOT NULL CHECK(ok_n >= 0),
  timeout_n INTEGER NOT NULL CHECK(timeout_n >= 0),
  refused_n INTEGER NOT NULL CHECK(refused_n >= 0),
  connect_error_n INTEGER NOT NULL CHECK(connect_error_n >= 0),
  dns_error_n INTEGER NOT NULL CHECK(dns_error_n >= 0),
  local_error_n INTEGER NOT NULL CHECK(local_error_n >= 0),
  latency_sum_us INTEGER NOT NULL CHECK(latency_sum_us >= 0),
  latency_min_us INTEGER,
  latency_max_us INTEGER,
  PRIMARY KEY(device_id,target_id,step_ms,bucket_ms),
  CHECK((ok_n=0 AND latency_sum_us=0 AND latency_min_us IS NULL AND latency_max_us IS NULL)
    OR (ok_n>0 AND latency_min_us IS NOT NULL AND latency_max_us IS NOT NULL
        AND latency_min_us >= 0 AND latency_max_us >= latency_min_us
        AND latency_sum_us BETWEEN latency_min_us*ok_n AND latency_max_us*ok_n))
) WITHOUT ROWID;
CREATE INDEX tcp_bucket_retention ON tcping_buckets(step_ms,bucket_ms);

CREATE TABLE metric_buckets (
  device_id TEXT NOT NULL,
  step_ms INTEGER NOT NULL CHECK(step_ms IN (60000,3600000)),
  bucket_ms INTEGER NOT NULL CHECK(bucket_ms >= 0 AND bucket_ms % step_ms = 0),
  samples INTEGER NOT NULL CHECK(samples >= 0),
  covered_ms INTEGER NOT NULL CHECK(covered_ms BETWEEN 0 AND step_ms),
  cpu_pct_ms REAL NOT NULL DEFAULT 0,
  cpu_valid_ms INTEGER NOT NULL DEFAULT 0 CHECK(cpu_valid_ms BETWEEN 0 AND step_ms),
  cpu_peak_pct REAL CHECK(cpu_peak_pct BETWEEN 0 AND 100),
  mem_pct_ms REAL NOT NULL DEFAULT 0,
  mem_valid_ms INTEGER NOT NULL DEFAULT 0 CHECK(mem_valid_ms BETWEEN 0 AND step_ms),
  disk_used_bytes INTEGER,
  disk_total_bytes INTEGER,
  disk_seen_ms INTEGER,
  rx_bytes INTEGER NOT NULL DEFAULT 0 CHECK(rx_bytes >= 0),
  tx_bytes INTEGER NOT NULL DEFAULT 0 CHECK(tx_bytes >= 0),
  net_valid_ms INTEGER NOT NULL DEFAULT 0 CHECK(net_valid_ms BETWEEN 0 AND step_ms),
  PRIMARY KEY(device_id,step_ms,bucket_ms)
) WITHOUT ROWID;
CREATE INDEX metric_retention ON metric_buckets(step_ms,bucket_ms);

CREATE TABLE metric_cursor (
  device_id TEXT PRIMARY KEY NOT NULL,
  conn_gen INTEGER NOT NULL,
  revision INTEGER NOT NULL,
  sample_no INTEGER NOT NULL,
  counter_epoch TEXT,
  rx_counter TEXT,
  tx_counter TEXT,
  seen_at INTEGER NOT NULL
);

PRAGMA user_version=1;
