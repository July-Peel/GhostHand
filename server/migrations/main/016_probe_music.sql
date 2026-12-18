-- GhostHand 2.0 Main Database Migration v15 -> v16
-- Preserves all 30 existing v15 tables untouched; adds 4 new tables (total 34).

CREATE TABLE device_probe_config (
  device_id TEXT PRIMARY KEY NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
  enabled INTEGER NOT NULL DEFAULT 0 CHECK(enabled IN (0,1)),
  host_enabled INTEGER NOT NULL DEFAULT 0 CHECK(host_enabled IN (0,1)),
  period_ms INTEGER NOT NULL DEFAULT 15000 CHECK(period_ms BETWEEN 1000 AND 3600000),
  revision INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0),
  applied_revision INTEGER CHECK(applied_revision BETWEEN 0 AND revision),
  protocol_version INTEGER NOT NULL DEFAULT 0 CHECK(protocol_version >= 0),
  fields_json TEXT NOT NULL DEFAULT '[]',
  capability_seen_at INTEGER,
  applied_at INTEGER,
  updated_by INTEGER REFERENCES users(id),
  updated_at INTEGER NOT NULL
);
CREATE INDEX probe_enabled ON device_probe_config(enabled,device_id);

CREATE TABLE probe_targets (
  target_id TEXT PRIMARY KEY NOT NULL,
  device_id TEXT NOT NULL REFERENCES device_probe_config(device_id) ON DELETE CASCADE,
  label TEXT NOT NULL CHECK(length(trim(label)) BETWEEN 1 AND 80),
  host TEXT NOT NULL CHECK(length(host) BETWEEN 1 AND 253),
  port INTEGER NOT NULL CHECK(port BETWEEN 1 AND 65535),
  family TEXT NOT NULL CHECK(family IN ('auto','ipv4','ipv6')),
  interval_ms INTEGER NOT NULL DEFAULT 15000 CHECK(interval_ms BETWEEN 5000 AND 3600000),
  timeout_ms INTEGER NOT NULL DEFAULT 2000 CHECK(timeout_ms BETWEEN 250 AND 10000 AND timeout_ms < interval_ms),
  enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1)),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  retired_at INTEGER,
  CHECK(retired_at IS NULL OR enabled=0)
);
CREATE UNIQUE INDEX tcp_target_endpoint
  ON probe_targets(device_id,host,port,family) WHERE retired_at IS NULL;
CREATE INDEX tcp_target_dispatch ON probe_targets(device_id,retired_at,enabled);

CREATE TABLE probe_purge_queue (
  device_id TEXT PRIMARY KEY NOT NULL,
  requested_at INTEGER NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
  next_attempt_at INTEGER NOT NULL,
  last_error TEXT
);
CREATE INDEX probe_purge_due ON probe_purge_queue(next_attempt_at);

CREATE TABLE music_requests (
  request_id TEXT PRIMARY KEY NOT NULL,
  user_id INTEGER NOT NULL REFERENCES users(id),
  device_id TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
  idempotency_key TEXT NOT NULL,
  request_hash TEXT NOT NULL,
  action TEXT NOT NULL CHECK(action IN
    ('music.search','music.play','music.control','music.download',
     'download.pause','download.resume','download.cancel','download.status')),
  state TEXT NOT NULL CHECK(state IN
    ('accepted','sent','running','succeeded','failed','cancelled','unknown')),
  job_id TEXT,
  session_id TEXT,
  result_json TEXT,
  error_code TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  UNIQUE(user_id,device_id,idempotency_key)
);
CREATE INDEX music_request_device ON music_requests(device_id,updated_at DESC);
CREATE INDEX music_request_job ON music_requests(device_id,job_id);
CREATE INDEX music_request_expiry ON music_requests(expires_at);

PRAGMA user_version=16;
