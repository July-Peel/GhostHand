-- GhostHand 2.0 Main Database Migration v18 -> v19
-- Adds explicit user-defined `sort_order` columns for `devices` and `probe_targets`.

ALTER TABLE devices ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;
ALTER TABLE probe_targets ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;

PRAGMA user_version = 19;
