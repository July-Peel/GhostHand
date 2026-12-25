-- GhostHand 2.0 Main Database Migration v17 -> v18
-- Adds global TCPing target preset pool (`probe_target_presets`) and links `probe_targets` via optional `preset_id` & `color`.

CREATE TABLE probe_target_presets (
  preset_id TEXT PRIMARY KEY NOT NULL,
  label TEXT NOT NULL CHECK(length(trim(label)) BETWEEN 1 AND 80),
  host TEXT NOT NULL CHECK(length(host) BETWEEN 1 AND 253),
  port INTEGER NOT NULL CHECK(port BETWEEN 1 AND 65535),
  family TEXT NOT NULL CHECK(family IN ('auto','ipv4','ipv6')),
  interval_ms INTEGER NOT NULL DEFAULT 15000 CHECK(interval_ms BETWEEN 5000 AND 3600000),
  timeout_ms INTEGER NOT NULL DEFAULT 2000 CHECK(timeout_ms BETWEEN 250 AND 10000 AND timeout_ms < interval_ms),
  color TEXT NOT NULL DEFAULT '#38bdf8',
  sort_order INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX probe_preset_endpoint ON probe_target_presets(host, port, family);

ALTER TABLE probe_targets ADD COLUMN preset_id TEXT;
ALTER TABLE probe_targets ADD COLUMN color TEXT NOT NULL DEFAULT '';
CREATE INDEX probe_targets_preset ON probe_targets(preset_id) WHERE preset_id IS NOT NULL;

PRAGMA user_version = 18;
