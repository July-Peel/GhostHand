-- GhostHand 2.0 Core Audio Persistent Download Jobs Database v1 (Stage 4 M07)

CREATE TABLE audio_jobs (
  job_id TEXT PRIMARY KEY NOT NULL,
  request_id TEXT NOT NULL UNIQUE,
  request_hash TEXT NOT NULL,
  scope_id TEXT NOT NULL,
  track_id TEXT NOT NULL,
  recording_json TEXT NOT NULL,
  options_json TEXT NOT NULL,
  source_hash TEXT,
  quality TEXT NOT NULL,
  state TEXT NOT NULL CHECK(state IN
    ('queued','resolving','transferring','verifying','committing','completed',
     'waiting_network','paused','failed','cancelled')),
  attempt_id TEXT,
  offset_bytes INTEGER NOT NULL DEFAULT 0 CHECK(offset_bytes >= 0),
  total_bytes INTEGER CHECK(total_bytes IS NULL OR total_bytes >= offset_bytes),
  resource_tag TEXT,
  part_path TEXT,
  final_path TEXT NOT NULL,
  file_sha256 TEXT,
  error_code TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX audio_jobs_schedule ON audio_jobs(state,updated_at);
CREATE INDEX audio_jobs_track ON audio_jobs(scope_id,track_id,quality);
PRAGMA user_version=1;
